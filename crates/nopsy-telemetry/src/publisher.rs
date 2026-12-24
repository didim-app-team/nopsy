//! 스냅샷 발행: Valkey 키(`TTL 30s`)와 `CIRCUIT_OPEN` 전이 시 Pub/Sub 긴급 이벤트.

use std::collections::HashMap;

use async_trait::async_trait;
use nopsy_common::{
    CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, HEALTH_TTL_SECS, NpuEndpointHealthSnapshot, RoutingState,
};
use redis::aio::ConnectionManager;

#[async_trait]
pub trait SnapshotSink: Send {
    async fn publish(&mut self, snaps: &[NpuEndpointHealthSnapshot]) -> anyhow::Result<()>;
}

/// 이전 상태 대비 `CIRCUIT_OPEN`으로 새로 전이한 엔드포인트의 긴급 이벤트. `prev`를 갱신한다.
pub fn circuit_events(
    prev: &mut HashMap<String, RoutingState>,
    snaps: &[NpuEndpointHealthSnapshot],
) -> Vec<CircuitEvent> {
    let mut out = Vec::new();
    for s in snaps {
        let was = prev.insert(s.endpoint_id.clone(), s.routing_state);
        if s.routing_state == RoutingState::CircuitOpen && was != Some(RoutingState::CircuitOpen) {
            let reason = s
                .allocated_devices
                .iter()
                .find_map(|d| d.last_fault_event.clone())
                .unwrap_or_else(|| "DEVICE_STATE".to_string());
            out.push(CircuitEvent {
                endpoint_id: s.endpoint_id.clone(),
                reason,
                at_unix_ms: s.updated_at_unix_ms,
            });
        }
    }
    prev.retain(|k, _| snaps.iter().any(|s| &s.endpoint_id == k));
    out
}

pub struct ValkeySink {
    conn: ConnectionManager,
    prev: HashMap<String, RoutingState>,
}

impl ValkeySink {
    pub async fn connect(url: &str) -> redis::RedisResult<Self> {
        Ok(Self {
            conn: ConnectionManager::new(redis::Client::open(url)?).await?,
            prev: HashMap::new(),
        })
    }
}

#[async_trait]
impl SnapshotSink for ValkeySink {
    async fn publish(&mut self, snaps: &[NpuEndpointHealthSnapshot]) -> anyhow::Result<()> {
        // 전이 판정을 먼저 하고 긴급 이벤트를 스냅샷 쓰기보다 앞서 보낸다(소비자는 이벤트 시각 이후 스냅샷이 올 때까지 차단 유지).
        for ev in circuit_events(&mut self.prev, snaps) {
            let _: i64 = redis::cmd("PUBLISH")
                .arg(CIRCUIT_CHANNEL)
                .arg(serde_json::to_string(&ev)?)
                .query_async(&mut self.conn)
                .await?;
        }
        for s in snaps {
            let _: () = redis::cmd("SET")
                .arg(format!("{HEALTH_KEY_PREFIX}{}", s.endpoint_id))
                .arg(serde_json::to_string(s)?)
                .arg("EX")
                .arg(HEALTH_TTL_SECS)
                .query_async(&mut self.conn)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use nopsy_common::ServingRole;

    use super::*;

    fn snap(id: &str, st: RoutingState) -> NpuEndpointHealthSnapshot {
        NpuEndpointHealthSnapshot {
            endpoint_id: id.into(),
            node_name: "n".into(),
            pod_name: id.into(),
            model_name: "m".into(),
            serving_role: ServingRole::Agg,
            backend_endpoint: "http://x".into(),
            npu_product: "p".into(),
            model_impl: "transformers".into(),
            allocated_devices: vec![],
            vllm_queue_waiting: 0,
            vllm_kv_cache_usage_pct: 0.0,
            routing_state: st,
            weight_multiplier: st.weight_multiplier(),
            updated_at_unix_ms: 7,
        }
    }

    #[test]
    fn emits_event_only_on_transition_into_open() {
        let mut prev = HashMap::new();
        assert!(circuit_events(&mut prev, &[snap("a", RoutingState::Healthy)]).is_empty());
        let ev = circuit_events(
            &mut prev,
            &[snap("a", RoutingState::CircuitOpen), snap("b", RoutingState::Healthy)],
        );
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].endpoint_id.as_str(), ev[0].at_unix_ms), ("a", 7));
        assert!(
            circuit_events(&mut prev, &[snap("a", RoutingState::CircuitOpen)]).is_empty(),
            "이미 OPEN이면 재발행 없음"
        );
        circuit_events(&mut prev, &[snap("a", RoutingState::Degraded)]);
        assert_eq!(
            circuit_events(&mut prev, &[snap("a", RoutingState::CircuitOpen)]).len(),
            1,
            "재전이는 다시 발행"
        );
    }

    #[test]
    fn first_sighting_as_open_publishes() {
        let mut prev = HashMap::new();
        assert_eq!(
            circuit_events(&mut prev, &[snap("a", RoutingState::CircuitOpen)]).len(),
            1
        );
    }
}
