//! 실제 Valkey 필요: `NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test -- --ignored`
//! telemetry가 쓰는 계약(키·TTL·채널)을 직접 시뮬레이션해 gateway 동기화를 검증한다.

use std::sync::Arc;
use std::time::Duration;

use nopsy_common::{
    CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, HEALTH_TTL_SECS, NpuEndpointHealthSnapshot, RoutingState,
    ServingRole,
};
use nopsy_gateway::health::{HealthTable, system_clock};
use nopsy_gateway::valkey_sync;
use redis::AsyncCommands;

fn url() -> String {
    std::env::var("NOPSY_TEST_VALKEY_URL").expect("NOPSY_TEST_VALKEY_URL")
}

fn snap(id: &str, model: &str, state: RoutingState) -> NpuEndpointHealthSnapshot {
    NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "n".into(),
        pod_name: id.into(),
        model_name: model.into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: "http://x:8000".into(),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: vec![],
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 0.0,
        routing_state: state,
        weight_multiplier: state.weight_multiplier(),
        updated_at_unix_ms: (system_clock())(),
    }
}

async fn eventually<F: Fn() -> bool>(f: F) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("condition not reached in 5s");
}

#[tokio::test]
#[ignore]
async fn snapshot_sync_expiry_and_circuit_broadcast() {
    let model = format!("m-{}", uuid::Uuid::now_v7().simple());
    let (a, b) = (
        format!("a-{}", uuid::Uuid::now_v7().simple()),
        format!("b-{}", uuid::Uuid::now_v7().simple()),
    );
    let client = redis::Client::open(url()).unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();
    for (id, st) in [(&a, RoutingState::Healthy), (&b, RoutingState::Healthy)] {
        let _: () = conn
            .set_ex(
                format!("{HEALTH_KEY_PREFIX}{id}"),
                serde_json::to_string(&snap(id, &model, st)).unwrap(),
                HEALTH_TTL_SECS,
            )
            .await
            .unwrap();
    }

    let table = Arc::new(HealthTable::new(system_clock()));
    let _tasks = valkey_sync::spawn(&url(), table.clone()).await.unwrap();
    eventually(|| table.views_for_model(&model).len() == 2).await;
    assert_eq!(table.state_of(&a), Some(RoutingState::Healthy));

    // 긴급 브로드캐스트는 다음 2s 동기화를 기다리지 않고 즉시 반영된다.
    tokio::time::sleep(Duration::from_millis(300)).await; // 구독 준비
    let ev = CircuitEvent {
        endpoint_id: a.clone(),
        reason: "TDR_EVENT".into(),
        at_unix_ms: (system_clock())() + 1,
    };
    let _: i64 = conn
        .publish(CIRCUIT_CHANNEL, serde_json::to_string(&ev).unwrap())
        .await
        .unwrap();
    eventually(|| table.state_of(&a) == Some(RoutingState::CircuitOpen)).await;
    assert_eq!(table.state_of(&b), Some(RoutingState::Healthy));

    // 키 만료/삭제 → 다음 동기화에서 엔드포인트 제거
    let _: i64 = conn.del(format!("{HEALTH_KEY_PREFIX}{b}")).await.unwrap();
    eventually(|| table.state_of(&b).is_none()).await;
    let _: i64 = conn.del(format!("{HEALTH_KEY_PREFIX}{a}")).await.unwrap();
}
