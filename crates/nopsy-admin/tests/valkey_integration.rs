use std::time::Duration;

use futures::StreamExt;
use nopsy_admin::valkey::{AdminValkey, RealValkey};
use nopsy_common::{
    CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, NpuEndpointHealthSnapshot, RoutingState, ServingRole,
};
use redis::AsyncCommands;

#[tokio::test]
#[ignore = "needs Valkey (NOPSY_TEST_VALKEY_URL)"]
async fn real_valkey_usage_inflight_endpoints_and_circuit_pubsub() {
    let url = std::env::var("NOPSY_TEST_VALKEY_URL").unwrap_or_else(|_| "redis://127.0.0.1:6390".to_string());
    let rv = RealValkey::connect(&url).await.unwrap();
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();

    // Seed usage hash, inflight zset, and health snapshot
    let usage_key = "nopsy:usage:ten_int:vk_int:20261225";
    let inflight_key = "nopsy:quota:ten_int:vk_int:inflight";
    let ep_key = format!("{HEALTH_KEY_PREFIX}ep-int-0");
    let _: () = redis::cmd("DEL")
        .arg(&[usage_key, inflight_key, ep_key.as_str()])
        .query_async(&mut conn)
        .await
        .unwrap();

    let _: () = conn
        .hset_multiple(
            usage_key,
            &[
                ("exaone:requests", 7_u64),
                ("exaone:prompt_tokens", 100_u64),
                ("exaone:completion_tokens", 50_u64),
            ],
        )
        .await
        .unwrap();
    let now_ms = 1_798_156_800_000_u64;
    let _: () = conn
        .zadd(inflight_key, "lease-old", (now_ms - 10) as f64)
        .await
        .unwrap();
    let _: () = conn
        .zadd(inflight_key, "lease-active", (now_ms + 5000) as f64)
        .await
        .unwrap();

    let snap = NpuEndpointHealthSnapshot {
        endpoint_id: "ep-int-0".into(),
        node_name: "n1".into(),
        pod_name: "p1".into(),
        model_name: "exaone".into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: "http://10.0.0.2:8000".into(),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: Vec::new(),
        vllm_queue_waiting: 0,
        vllm_kv_cache_usage_pct: 12.0,
        routing_state: RoutingState::Healthy,
        weight_multiplier: 1.0,
        updated_at_unix_ms: now_ms,
    };
    let _: () = conn.set(&ep_key, serde_json::to_string(&snap).unwrap()).await.unwrap();

    let usage = rv.scan_usage().await.unwrap();
    assert!(
        usage
            .iter()
            .any(|u| u.key_id == "vk_int" && u.fields.get("exaone:requests") == Some(&7))
    );
    assert_eq!(rv.key_inflight("ten_int", "vk_int", now_ms).await.unwrap(), 1);
    let snaps = rv.endpoint_snapshots().await.unwrap();
    assert!(snaps.iter().any(|s| s.endpoint_id == "ep-int-0"));

    // Live Pub/Sub
    let mut sub = rv.subscribe_circuit().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ev = CircuitEvent {
        endpoint_id: "ep-int-0".into(),
        reason: "TDR_EVENT".into(),
        at_unix_ms: now_ms,
    };
    let _: () = conn
        .publish(CIRCUIT_CHANNEL, serde_json::to_string(&ev).unwrap())
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), sub.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, ev);
}
