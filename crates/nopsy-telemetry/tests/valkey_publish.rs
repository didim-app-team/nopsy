//! 실제 Valkey 필요: `NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test -- --ignored`

use std::time::Duration;

use futures_util_shim::next_message;
use nopsy_common::{
    CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, NpuEndpointHealthSnapshot, RoutingState, ServingRole,
};
use nopsy_telemetry::publisher::{SnapshotSink, ValkeySink};
use redis::AsyncCommands;

mod futures_util_shim {
    use redis::aio::PubSub;
    pub async fn next_message(ps: &mut PubSub) -> Option<redis::Msg> {
        use tokio_stream::StreamExt;
        ps.on_message().next().await
    }
}

fn url() -> String {
    std::env::var("NOPSY_TEST_VALKEY_URL").expect("NOPSY_TEST_VALKEY_URL")
}

fn snap(id: &str, st: RoutingState) -> NpuEndpointHealthSnapshot {
    NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "n".into(),
        pod_name: id.into(),
        model_name: "m".into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: "http://x:8000".into(),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: vec![],
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 0.0,
        routing_state: st,
        weight_multiplier: st.weight_multiplier(),
        updated_at_unix_ms: 123,
    }
}

#[tokio::test]
#[ignore]
async fn publishes_snapshot_with_ttl_and_broadcasts_open_transition() {
    let id = format!("ep-{}", uuid::Uuid::now_v7().simple());
    let client = redis::Client::open(url()).unwrap();
    let mut ps = client.get_async_pubsub().await.unwrap();
    ps.subscribe(CIRCUIT_CHANNEL).await.unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();

    let mut sink = ValkeySink::connect(&url()).await.unwrap();
    sink.publish(&[snap(&id, RoutingState::Healthy)]).await.unwrap();
    let key = format!("{HEALTH_KEY_PREFIX}{id}");
    let stored: NpuEndpointHealthSnapshot = serde_json::from_str(&conn.get::<_, String>(&key).await.unwrap()).unwrap();
    assert_eq!(stored.routing_state, RoutingState::Healthy);
    let ttl: i64 = conn.ttl(&key).await.unwrap();
    assert!((1..=30).contains(&ttl), "ttl={ttl}");

    sink.publish(&[snap(&id, RoutingState::CircuitOpen)]).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(3), next_message(&mut ps))
        .await
        .unwrap()
        .unwrap();
    let ev: CircuitEvent = serde_json::from_str(&msg.get_payload::<String>().unwrap()).unwrap();
    assert_eq!(ev.endpoint_id, id);
    let _: i64 = conn.del(&key).await.unwrap();
}
