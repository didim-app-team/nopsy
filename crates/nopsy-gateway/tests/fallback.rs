//! 가상 모델 라우팅·폴백 통합 테스트 (ARCHITECTURE.md §3.7).

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use common::{TOKEN, key, post_json, send};
use nopsy_common::{
    AllowAllGuardrail, Endpoint, ModelSpec, NpuEndpointHealthSnapshot, RoutingState, ServingRole, VirtualModelsFile,
};
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::health::{HealthTable, system_clock};
use nopsy_gateway::health_router::HealthAwareEndpointRouter;
use nopsy_gateway::keystore::StaticKeyStore;
use nopsy_gateway::state::AppState;
use serde_json::{Value, json};

type Log = Arc<Mutex<Vec<Value>>>;

/// 고정 상태 코드로 응답하는 업스트림. 수신 본문을 기록한다.
async fn mock(status: u16) -> (SocketAddr, Log) {
    let log = Log::default();
    async fn h(State((status, log)): State<(u16, Log)>, Json(body): Json<Value>) -> impl IntoResponse {
        log.lock().unwrap().push(body);
        if status == 200 {
            (
                StatusCode::OK,
                Json(json!({"choices":[{"message":{"role":"assistant","content":"ok"}}],
                            "usage":{"prompt_tokens":3,"completion_tokens":2}})),
            )
        } else {
            (
                StatusCode::from_u16(status).unwrap(),
                Json(json!({"error": format!("status {status}")})),
            )
        }
    }
    let app = Router::new()
        .route("/v1/chat/completions", post(h))
        .with_state((status, log.clone()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (addr, log)
}

/// 아무도 듣지 않는 주소(연결 거부).
async fn dead_addr() -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    l.local_addr().unwrap()
}

const MODELS: &str = "
- { name: primary, task: chat, max_model_len: 8192 }
- { name: secondary, task: chat, max_model_len: 8192 }
";
const VIRTUALS: &str = "
virtual_models:
  - name: auto
    task: chat
    default_targets: [{ model: primary, tier: 0 }, { model: secondary, tier: 1 }]
  - name: strict
    task: chat
    max_fallback_attempts: 0
    default_targets: [{ model: primary, tier: 0 }, { model: secondary, tier: 1 }]
";

fn catalog() -> Arc<CatalogRouter> {
    let models: Vec<ModelSpec> = serde_yaml::from_str(MODELS).unwrap();
    let v = serde_yaml::from_str::<VirtualModelsFile>(VIRTUALS)
        .unwrap()
        .virtual_models;
    Arc::new(CatalogRouter::try_new(models, v).unwrap())
}

fn app_static(primary: SocketAddr, secondary: SocketAddr) -> (Router, AppState) {
    let ep = |id: &str, a: SocketAddr| Endpoint {
        id: id.into(),
        base_url: format!("http://{a}"),
        pool: format!("pool-{id}"),
    };
    let eps = vec![
        ("primary".to_string(), vec![ep("p", primary)]),
        ("secondary".to_string(), vec![ep("s", secondary)]),
    ];
    let mut k = key();
    k.allowed_models = vec!["auto".into(), "strict".into(), "primary".into()];
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(vec![k])),
        catalog(),
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(AllowAllGuardrail),
    );
    (nopsy_gateway::build_router(state.clone()), state)
}

fn chat(model: &str) -> Value {
    json!({"model": model, "messages": [{"role":"user","content":"hi"}]})
}

fn fallback_metric(state: &AppState) -> String {
    state
        .metrics
        .render()
        .lines()
        .filter(|l| l.starts_with("nopsy_model_fallbacks_total{"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn falls_back_to_next_tier_on_5xx_and_429() {
    for failing in [500u16, 503, 429] {
        let (p, plog) = mock(failing).await;
        let (s, slog) = mock(200).await;
        let (app, state) = app_static(p, s);
        let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
        assert_eq!(r.status, 200, "{failing}: {}", r.text());
        assert_eq!(r.headers["x-nopsy-resolved-model"], "secondary");
        assert_eq!(r.headers["x-nopsy-backend-pool"], "pool-s");
        assert_eq!(
            r.headers["x-nopsy-cache-status"], "BYPASS",
            "폴백 응답은 캐시 대상이 아님"
        );
        assert_eq!(plog.lock().unwrap().len(), 1);
        assert_eq!(slog.lock().unwrap()[0]["model"], "secondary", "업스트림 모델명 치환");
        assert!(fallback_metric(&state).contains(r#"from_model="primary",to_model="secondary"} 1"#));
        // 정산·요청 메트릭은 최종 모델로 기록된다.
        tokio::task::yield_now().await;
        let text = state.metrics.render();
        let line = |m: &str| {
            text.lines()
                .any(|l| l.starts_with("nopsy_requests_total{") && l.contains(&format!("model=\"{m}\"")))
        };
        assert!(line("secondary"), "{text}");
        assert!(!line("primary"));
    }
}

#[tokio::test]
async fn client_4xx_is_not_retried() {
    let (p, plog) = mock(400).await;
    let (s, slog) = mock(200).await;
    let (app, state) = app_static(p, s);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.headers["x-nopsy-resolved-model"], "primary");
    assert_eq!(plog.lock().unwrap().len(), 1);
    assert!(slog.lock().unwrap().is_empty());
    assert!(fallback_metric(&state).is_empty());
}

#[tokio::test]
async fn connection_failure_falls_back() {
    let (s, _slog) = mock(200).await;
    let (app, _) = app_static(dead_addr().await, s);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["x-nopsy-resolved-model"], "secondary");
}

#[tokio::test]
async fn last_candidate_error_is_returned_as_is() {
    let (p, plog) = mock(500).await;
    let (s, slog) = mock(502).await;
    let (app, _) = app_static(p, s);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(r.status, 502);
    assert_eq!((plog.lock().unwrap().len(), slog.lock().unwrap().len()), (1, 1));
}

#[tokio::test]
async fn max_fallback_attempts_zero_and_real_models_do_not_fall_back() {
    let (p, _) = mock(500).await;
    let (s, slog) = mock(200).await;
    let (app, state) = app_static(p, s);
    for model in ["strict", "primary"] {
        let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat(model))).await;
        assert_eq!(r.status, 500, "{model}");
    }
    assert!(slog.lock().unwrap().is_empty());
    assert!(fallback_metric(&state).is_empty());
}

#[tokio::test]
async fn all_endpoints_circuit_open_skips_to_next_tier_before_calling() {
    let (p, plog) = mock(200).await;
    let (s, slog) = mock(200).await;
    let table = Arc::new(HealthTable::new(system_clock()));
    let snap = |id: &str, model: &str, a: SocketAddr, st: RoutingState| NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "n".into(),
        pod_name: id.into(),
        model_name: model.into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: format!("http://{a}"),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: vec![],
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 0.0,
        routing_state: st,
        weight_multiplier: st.weight_multiplier(),
        updated_at_unix_ms: (system_clock())(),
    };
    table.replace_snapshots(vec![
        snap("pod-p", "primary", p, RoutingState::CircuitOpen),
        snap("pod-s", "secondary", s, RoutingState::Healthy),
    ]);
    let mut k = key();
    k.allowed_models = vec!["auto".into()];
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(vec![k])),
        catalog(),
        Arc::new(HealthAwareEndpointRouter::new(table)),
        Arc::new(AllowAllGuardrail),
    );
    let app = nopsy_gateway::build_router(state.clone());
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["x-nopsy-resolved-model"], "secondary");
    assert!(plog.lock().unwrap().is_empty(), "차단된 모델에는 요청을 보내지 않는다");
    assert_eq!(slog.lock().unwrap().len(), 1);
    assert!(fallback_metric(&state).contains(r#"from_model="primary",to_model="secondary"} 1"#));
}

#[tokio::test]
async fn virtual_model_grants_access_to_targets_and_unauthorized_names_are_forbidden() {
    let (p, _) = mock(200).await;
    let (s, _) = mock(200).await;
    let (app, _) = app_static(p, s);
    // 키는 `auto`만 허용(+primary) → `secondary` 직접 호출은 403
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("secondary"))).await;
    assert_eq!(r.status, 403);
    assert_eq!(
        send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto")))
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn models_lists_virtual_models_allowed_for_the_key() {
    let (p, _) = mock(200).await;
    let (s, _) = mock(200).await;
    let (app, _) = app_static(p, s);
    let req = axum::http::Request::builder()
        .uri("/v1/models")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let r = send(&app, req).await;
    let data = r.json()["data"].clone();
    let ids: Vec<&str> = data
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["primary", "auto", "strict"], "키가 허용한 실제·가상 모델만");
    let auto = &data[1];
    assert_eq!(
        (auto["x_nopsy_virtual"].clone(), auto["x_nopsy_task"].clone()),
        (json!(true), json!("chat"))
    );
}

#[tokio::test]
async fn pd_pool_is_called_as_one_endpoint_and_full_role_outage_falls_back_to_next_tier() {
    let (pool, plog) = mock(200).await;
    let (s, slog) = mock(200).await;
    let table = Arc::new(HealthTable::new(system_clock()));
    let snap = |id: &str, model: &str, a: SocketAddr, role: ServingRole, st: RoutingState| NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "n".into(),
        pod_name: id.into(),
        model_name: model.into(),
        serving_role: role,
        // P/D Pod의 개별 주소는 게이트웨이가 직접 쓰지 않는다(풀 URL만 사용).
        backend_endpoint: format!("http://{a}"),
        npu_product: "RBLN-CR13".into(),
        model_impl: "vllm".into(),
        allocated_devices: vec![],
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 0.0,
        routing_state: st,
        weight_multiplier: st.weight_multiplier(),
        updated_at_unix_ms: (system_clock())(),
    };
    let dead = dead_addr().await;
    let snaps = |decode: RoutingState| {
        vec![
            snap("p0", "primary", dead, ServingRole::Prefill, RoutingState::Healthy),
            snap("d0", "primary", dead, ServingRole::Decode, decode),
            snap("pod-s", "secondary", s, ServingRole::Agg, RoutingState::Healthy),
        ]
    };
    table.replace_snapshots(snaps(RoutingState::Healthy));
    let mut models: Vec<ModelSpec> = serde_yaml::from_str(MODELS).unwrap();
    models[0].pool_endpoint = Some(format!("http://{pool}"));
    let virtuals = serde_yaml::from_str::<VirtualModelsFile>(VIRTUALS)
        .unwrap()
        .virtual_models;
    let mut k = key();
    k.allowed_models = vec!["auto".into()];
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(vec![k])),
        Arc::new(CatalogRouter::try_new(models, virtuals).unwrap()),
        Arc::new(HealthAwareEndpointRouter::new(table.clone())),
        Arc::new(AllowAllGuardrail),
    );
    let app = nopsy_gateway::build_router(state.clone());

    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(
        (r.status.as_u16(), r.headers["x-nopsy-resolved-model"].to_str().unwrap()),
        (200, "primary")
    );
    assert_eq!(plog.lock().unwrap().len(), 1, "풀 URL로 호출");

    // decode 역할이 전멸하면 풀이 CIRCUIT_OPEN → 호출 없이 다음 티어.
    table.replace_snapshots(snaps(RoutingState::CircuitOpen));
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat("auto"))).await;
    assert_eq!(
        (r.status.as_u16(), r.headers["x-nopsy-resolved-model"].to_str().unwrap()),
        (200, "secondary")
    );
    assert_eq!(plog.lock().unwrap().len(), 1);
    assert_eq!(slog.lock().unwrap().len(), 1);
}
