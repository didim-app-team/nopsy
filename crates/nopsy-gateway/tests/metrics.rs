mod common;

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use nopsy_common::{Lease, QuotaError, QuotaLimiter, Usage, VirtualKey};
use nopsy_gateway::metrics::metrics_router;
use serde_json::json;

/// 쿼터 거절 시나리오용: 항상 RPM 초과.
struct RejectAll;

#[async_trait]
impl QuotaLimiter for RejectAll {
    async fn acquire(&self, _k: &VirtualKey, _r: &str, _e: u64) -> Result<Lease, QuotaError> {
        Err(QuotaError::Rpm)
    }
    async fn settle(&self, _k: &VirtualKey, _l: Lease, _m: &str, _u: Option<Usage>, _c: bool) {}
}

/// `name{...}`로 시작하고 모든 라벨 조각을 포함하는 시계열의 값.
fn value(text: &str, name: &str, labels: &[&str]) -> Option<f64> {
    text.lines()
        .filter(|l| l.starts_with(&format!("{name}{{")) && labels.iter().all(|k| l.contains(k)))
        .map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap())
        .reduce(|a, b| a + b)
}

async fn scrape(app: &axum::Router) -> String {
    let r = send(app, Request::builder().uri("/metrics").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::OK);
    r.text()
}

fn chat(stream: bool) -> serde_json::Value {
    json!({"model":"exaone","stream":stream,"messages":[{"role":"user","content":"hi"}]})
}

#[tokio::test]
async fn scrape_matches_executed_scenarios() {
    let (addr, _m) = spawn_mock().await;
    let st = state(addr);
    let public = nopsy_gateway::build_router(st.clone());
    let metrics = metrics_router(st.metrics.clone());

    send(&public, post_json("/v1/chat/completions", Some(TOKEN), chat(false))).await;
    send(&public, post_json("/v1/chat/completions", Some(TOKEN), chat(true))).await;
    send(
        &public,
        post_json("/v1/embeddings", Some(TOKEN), json!({"model":"bge-m3","input":"x"})),
    )
    .await;
    // 태스크 불일치 400, 인증 실패 401
    send(
        &public,
        post_json("/v1/embeddings", Some(TOKEN), json!({"model":"exaone","input":"x"})),
    )
    .await;
    send(&public, post_json("/v1/chat/completions", None, chat(false))).await;

    let t = scrape(&metrics).await;
    let ok_chat = [
        "tenant_id=\"ten\"",
        "task=\"chat\"",
        "model=\"exaone\"",
        "status_class=\"2xx\"",
    ];
    assert_eq!(value(&t, "nopsy_requests_total", &ok_chat), Some(2.0));
    assert_eq!(
        value(
            &t,
            "nopsy_requests_total",
            &[
                "task=\"embedding\"",
                "model=\"bge-m3\"",
                "protocol=\"openai_embeddings\"",
                "2xx"
            ]
        ),
        Some(1.0)
    );
    assert_eq!(
        value(&t, "nopsy_tokens_total", &["task=\"chat\"", "type=\"prompt\""]),
        Some(6.0)
    );
    assert_eq!(
        value(&t, "nopsy_tokens_total", &["task=\"chat\"", "type=\"completion\""]),
        Some(4.0)
    );
    assert_eq!(
        value(&t, "nopsy_tokens_total", &["task=\"embedding\"", "type=\"prompt\""]),
        Some(4.0)
    );
    assert_eq!(
        value(
            &t,
            "nopsy_request_duration_seconds_count",
            &["task=\"chat\"", "model=\"exaone\""]
        ),
        Some(2.0)
    );
    assert_eq!(
        value(&t, "nopsy_ttft_seconds_count", &["model=\"exaone\""]),
        Some(1.0),
        "스트림만 TTFT 기록"
    );
    assert_eq!(
        value(
            &t,
            "nopsy_guardrail_actions_total",
            &["stage=\"input\"", "action=\"ALLOW\""]
        ),
        Some(3.0)
    );
    // 거절은 입력 값이 라벨 카디널리티를 키우지 않도록 unknown으로 기록
    assert_eq!(
        value(
            &t,
            "nopsy_requests_total",
            &["task=\"embedding\"", "model=\"unknown\"", "status_class=\"4xx\""]
        ),
        Some(1.0)
    );
    assert_eq!(
        value(
            &t,
            "nopsy_requests_total",
            &["tenant_id=\"unknown\"", "status_class=\"4xx\""]
        ),
        Some(1.0)
    );
    assert_eq!(value(&t, "nopsy_inflight_streams", &["tenant_id=\"ten\""]), Some(0.0));
    assert!(!t.contains("key_id") && !t.contains("vk_test"), "key_id는 라벨 금지");
}

#[tokio::test]
async fn quota_rejection_is_counted_and_public_listener_has_no_metrics() {
    let (addr, _m) = spawn_mock().await;
    let st = state(addr).with_quota(Arc::new(RejectAll));
    let public = nopsy_gateway::build_router(st.clone());
    let r = send(&public, post_json("/v1/chat/completions", Some(TOKEN), chat(false))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);

    let t = scrape(&metrics_router(st.metrics.clone())).await;
    assert_eq!(
        value(
            &t,
            "nopsy_quota_rejections_total",
            &["tenant_id=\"ten\"", "reason=\"rpm\""]
        ),
        Some(1.0)
    );
    assert_eq!(
        value(
            &t,
            "nopsy_requests_total",
            &["status_class=\"4xx\"", "model=\"exaone\""]
        ),
        Some(1.0)
    );
    assert_eq!(
        value(&t, "nopsy_inflight_streams", &["tenant_id=\"ten\""]),
        None,
        "승인 전 거절은 게이지 미변경"
    );

    let r = send(&public, Request::builder().uri("/metrics").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fallback_counter_is_exposed() {
    let (addr, _m) = spawn_mock().await;
    let st = state(addr);
    st.metrics.model_fallback("auto-primary", "auto-secondary");
    let t = scrape(&metrics_router(st.metrics.clone())).await;
    assert_eq!(
        value(
            &t,
            "nopsy_model_fallbacks_total",
            &["from_model=\"auto-primary\"", "to_model=\"auto-secondary\""]
        ),
        Some(1.0)
    );
}
