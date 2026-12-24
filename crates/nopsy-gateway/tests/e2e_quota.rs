//! Mock vllm + 실제 Valkey를 거치는 게이트웨이 쿼터·정산 종단 테스트 (`-- --ignored`).

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use nopsy_gateway::quota::ValkeyQuotaLimiter;
use redis::AsyncCommands;
use serde_json::json;

fn url() -> String {
    std::env::var("NOPSY_TEST_VALKEY_URL").expect("NOPSY_TEST_VALKEY_URL")
}

async fn app_with_quota(rpm: u32, budget: Option<u64>) -> (axum::Router, String, String, MockVllm) {
    let (addr, mock) = spawn_mock().await;
    let mut k = key();
    k.tenant_id = format!("ten_{}", uuid::Uuid::now_v7().simple());
    k.rpm_limit = rpm;
    k.daily_token_budget = budget;
    let (tenant, key_id) = (k.tenant_id.clone(), k.key_id.clone());
    let limiter = ValkeyQuotaLimiter::connect(&url()).await.unwrap();
    let state = state_with_key(addr, k).with_quota(Arc::new(limiter));
    (nopsy_gateway::build_router(state), tenant, key_id, mock)
}

async fn usage_hash(tenant: &str, key_id: &str) -> HashMap<String, u64> {
    let day = nopsy_gateway::quota::utc_yyyymmdd(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
    );
    let mut c = redis::Client::open(url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    // 스트림 정산은 Drop 경로의 비동기 태스크라 잠시 폴링한다.
    for _ in 0..50 {
        let h: HashMap<String, u64> = c.hgetall(format!("nopsy:usage:{tenant}:{key_id}:{day}")).await.unwrap();
        if !h.is_empty() {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    HashMap::new()
}

fn body(stream: bool) -> serde_json::Value {
    json!({"model":"exaone","stream":stream,"messages":[{"role":"user","content":"hi"}]})
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn rpm_exceeded_returns_429_with_code() {
    let (app, ..) = app_with_quota(1, None).await;
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json()["error"]["code"], "rpm_limit");
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn non_stream_and_stream_usage_are_settled_per_model() {
    let (app, tenant, key_id, _m) = app_with_quota(100, None).await;
    send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(true))).await;
    // 두 요청 모두 mock usage = 3 + 2
    let mut h = usage_hash(&tenant, &key_id).await;
    for _ in 0..50 {
        if h.get("exaone:requests") == Some(&2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        h = usage_hash(&tenant, &key_id).await;
    }
    assert_eq!(h["exaone:requests"], 2);
    assert_eq!(h["exaone:prompt_tokens"], 6);
    assert_eq!(h["exaone:completion_tokens"], 4);
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn daily_budget_exhaustion_returns_429() {
    let (app, tenant, key_id, _m) = app_with_quota(100, Some(5)).await;
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    assert_eq!(r.status, StatusCode::OK); // 3+2 = 5 → 한도 도달
    usage_hash(&tenant, &key_id).await;
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json()["error"]["code"], "daily_budget_exceeded");
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn invalid_requests_do_not_consume_quota() {
    let (app, ..) = app_with_quota(1, None).await;
    for _ in 0..3 {
        let r = send(
            &app,
            post_json("/v1/embeddings", Some(TOKEN), json!({"model":"exaone","input":"x"})),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body(false))).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn cache_hit_counts_request_and_cache_hit_but_no_tokens() {
    let (addr, mock) = spawn_mock().await;
    let mut k = key();
    k.tenant_id = format!("ten_{}", uuid::Uuid::now_v7().simple());
    let (tenant, key_id) = (k.tenant_id.clone(), k.key_id.clone());
    let limiter = ValkeyQuotaLimiter::connect(&url()).await.unwrap();
    let cache = nopsy_gateway::cache::store::TieredCache::new(nopsy_gateway::cache::CacheSettings::default(), None);
    let state = state_with_key(addr, k).with_quota(Arc::new(limiter)).with_cache(cache);
    let app = nopsy_gateway::build_router(state);
    let b = json!({"model":"exaone","temperature":0.0,"messages":[{"role":"user","content":"hi"}]});
    let a = send(&app, post_json("/v1/chat/completions", Some(TOKEN), b.clone())).await;
    assert_eq!(a.headers["x-nopsy-cache-status"], "MISS");
    let c = send(&app, post_json("/v1/chat/completions", Some(TOKEN), b)).await;
    assert_eq!(c.headers["x-nopsy-cache-status"], "HIT_L1");
    assert_eq!(mock.received.lock().unwrap().len(), 1);
    let mut h = usage_hash(&tenant, &key_id).await;
    for _ in 0..50 {
        if h.get("exaone:requests") == Some(&2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        h = usage_hash(&tenant, &key_id).await;
    }
    assert_eq!(h["exaone:requests"], 2);
    assert_eq!(h["exaone:cache_hits"], 1);
    assert_eq!(h["exaone:prompt_tokens"], 3, "적중 요청은 토큰을 집계하지 않는다");
    assert_eq!(h["exaone:completion_tokens"], 2);
}
