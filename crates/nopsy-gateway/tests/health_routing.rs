//! 헬스 인식 라우터를 HTTP 파이프라인에 연결한 통합 테스트 (Mock vllm 2대).

mod common;

use std::sync::Arc;

use common::*;
use nopsy_common::{AllowAllGuardrail, CircuitEvent, NpuEndpointHealthSnapshot, RoutingState, ServingRole};
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::health::{HealthTable, system_clock};
use nopsy_gateway::health_router::HealthAwareEndpointRouter;
use nopsy_gateway::keystore::StaticKeyStore;
use nopsy_gateway::state::AppState;
use serde_json::json;

fn snap(id: &str, addr: std::net::SocketAddr, state: RoutingState) -> NpuEndpointHealthSnapshot {
    NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "n".into(),
        pod_name: id.into(),
        model_name: "exaone".into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: format!("http://{addr}"),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: vec![],
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 10.0,
        routing_state: state,
        weight_multiplier: state.weight_multiplier(),
        updated_at_unix_ms: (system_clock())(),
    }
}

fn chat(system: &str) -> serde_json::Value {
    json!({"model":"exaone","messages":[{"role":"system","content":system},{"role":"user","content":"hi"}]})
}

#[tokio::test]
async fn requests_follow_prefix_affinity_and_skip_opened_pod() {
    let (addr_a, mock_a) = spawn_mock().await;
    let (addr_b, mock_b) = spawn_mock().await;
    let table = Arc::new(HealthTable::new(system_clock()));
    table.replace_snapshots(vec![
        snap("pod-a", addr_a, RoutingState::Healthy),
        snap("pod-b", addr_b, RoutingState::Healthy),
    ]);
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(vec![key()])),
        Arc::new(CatalogRouter::new(catalog())),
        Arc::new(HealthAwareEndpointRouter::new(table.clone())),
        Arc::new(AllowAllGuardrail),
    );
    let app = nopsy_gateway::build_router(state);

    let system = "You are the Nopsy support assistant. ".repeat(6);
    for _ in 0..5 {
        let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat(&system))).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.headers["x-nopsy-backend-pool"], "RBLN-CA25");
    }
    let (na, nb) = (
        mock_a.received.lock().unwrap().len(),
        mock_b.received.lock().unwrap().len(),
    );
    assert!(
        na == 5 && nb == 0 || na == 0 && nb == 5,
        "같은 앵커는 한 Pod로: a={na} b={nb}"
    );
    let home = if na == 5 { "pod-a" } else { "pod-b" };

    // 홈 Pod에 긴급 서킷 이벤트 → 이후 요청은 모두 다른 Pod로
    table.apply_circuit_event(CircuitEvent {
        endpoint_id: home.into(),
        reason: "TDR_EVENT".into(),
        at_unix_ms: (system_clock())() + 1,
    });
    for _ in 0..3 {
        assert_eq!(
            send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat(&system)))
                .await
                .status,
            200
        );
    }
    let (na2, nb2) = (
        mock_a.received.lock().unwrap().len(),
        mock_b.received.lock().unwrap().len(),
    );
    if home == "pod-a" {
        assert_eq!((na2, nb2), (5, 3));
    } else {
        assert_eq!((na2, nb2), (3, 5));
    }

    // 둘 다 차단되면 503
    let other = if home == "pod-a" { "pod-b" } else { "pod-a" };
    table.apply_circuit_event(CircuitEvent {
        endpoint_id: other.into(),
        reason: "CP_EVENT".into(),
        at_unix_ms: (system_clock())() + 1,
    });
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat(&system))).await;
    assert_eq!(r.status, 503, "{}", r.text());
}
