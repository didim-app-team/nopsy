//! 엔드포인트 헬스 스냅샷 테이블과 Staleness·긴급 서킷 판정 (ARCHITECTURE.md §3.5).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use nopsy_common::{CircuitEvent, NpuEndpointHealthSnapshot, RoutingState};

/// 이 경과 시간(ms) 초과 시 `DEGRADED`.
pub const STALE_DEGRADED_MS: u64 = 15_000;
/// 이 경과 시간(ms) 초과 시 `CIRCUIT_OPEN`.
pub const STALE_OPEN_MS: u64 = 30_000;
const EVENT_RETENTION_MS: u64 = 60_000;

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

#[derive(Default)]
struct Inner {
    snapshots: HashMap<String, NpuEndpointHealthSnapshot>,
    /// endpoint_id → 긴급 서킷 이벤트 시각. 이 시각 이후에 갱신된 스냅샷이 오면 해제된다.
    opened: HashMap<String, u64>,
}

pub struct HealthTable {
    inner: RwLock<Inner>,
    clock: Clock,
}

/// 라우터가 소비하는 판정 완료 뷰.
#[derive(Debug, Clone)]
pub struct EndpointView {
    pub snapshot: NpuEndpointHealthSnapshot,
    pub state: RoutingState,
}

impl HealthTable {
    pub fn new(clock: Clock) -> Self {
        Self {
            inner: RwLock::default(),
            clock,
        }
    }

    /// Valkey 동기화 결과로 전체 스냅샷을 교체한다(만료돼 사라진 엔드포인트는 제거).
    pub fn replace_snapshots(&self, snaps: Vec<NpuEndpointHealthSnapshot>) {
        let mut g = self.inner.write().unwrap();
        g.snapshots = snaps.into_iter().map(|s| (s.endpoint_id.clone(), s)).collect();
    }

    pub fn apply_circuit_event(&self, ev: CircuitEvent) {
        let now = (self.clock)();
        let mut g = self.inner.write().unwrap();
        g.opened.retain(|_, at| now.saturating_sub(*at) <= EVENT_RETENTION_MS);
        let e = g.opened.entry(ev.endpoint_id).or_insert(0);
        *e = (*e).max(ev.at_unix_ms);
    }

    fn judge(&self, snap: &NpuEndpointHealthSnapshot, opened: Option<u64>, now: u64) -> RoutingState {
        if opened.is_some_and(|at| snap.updated_at_unix_ms <= at) {
            return RoutingState::CircuitOpen;
        }
        let age = now.saturating_sub(snap.updated_at_unix_ms);
        if age > STALE_OPEN_MS {
            return RoutingState::CircuitOpen;
        }
        match (snap.routing_state, age > STALE_DEGRADED_MS) {
            (RoutingState::CircuitOpen, _) => RoutingState::CircuitOpen,
            (_, true) | (RoutingState::Degraded, _) => RoutingState::Degraded,
            (RoutingState::Healthy, false) => RoutingState::Healthy,
        }
    }

    /// 모델의 모든 엔드포인트(차단 포함)를 판정 결과와 함께 돌려준다. `endpoint_id` 순.
    pub fn views_for_model(&self, model: &str) -> Vec<EndpointView> {
        let now = (self.clock)();
        let g = self.inner.read().unwrap();
        let mut v: Vec<_> = g
            .snapshots
            .values()
            .filter(|s| s.model_name == model)
            .map(|s| EndpointView {
                state: self.judge(s, g.opened.get(&s.endpoint_id).copied(), now),
                snapshot: s.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.snapshot.endpoint_id.cmp(&b.snapshot.endpoint_id));
        v
    }

    pub fn state_of(&self, endpoint_id: &str) -> Option<RoutingState> {
        let now = (self.clock)();
        let g = self.inner.read().unwrap();
        g.snapshots
            .get(endpoint_id)
            .map(|s| self.judge(s, g.opened.get(endpoint_id).copied(), now))
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::sync::atomic::{AtomicU64, Ordering};

    use nopsy_common::{NpuEndpointHealthSnapshot, RoutingState, ServingRole};

    use super::*;

    pub fn manual_clock(start: u64) -> (Clock, Arc<AtomicU64>) {
        let t = Arc::new(AtomicU64::new(start));
        let t2 = t.clone();
        (Arc::new(move || t2.load(Ordering::SeqCst)), t)
    }

    pub fn snap(id: &str, model: &str, state: RoutingState, queue: u32, kv: f32, at: u64) -> NpuEndpointHealthSnapshot {
        NpuEndpointHealthSnapshot {
            endpoint_id: id.into(),
            node_name: "n".into(),
            pod_name: id.into(),
            model_name: model.into(),
            serving_role: ServingRole::Agg,
            backend_endpoint: format!("http://{id}:8000"),
            npu_product: "RBLN-CA25".into(),
            model_impl: "transformers".into(),
            allocated_devices: vec![],
            vllm_queue_waiting: queue,
            vllm_kv_cache_usage_pct: kv,
            routing_state: state,
            weight_multiplier: state.weight_multiplier(),
            updated_at_unix_ms: at,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::testutil::*;
    use super::*;

    fn table() -> (HealthTable, Arc<std::sync::atomic::AtomicU64>) {
        let (clock, t) = manual_clock(100_000);
        (HealthTable::new(clock), t)
    }

    #[test]
    fn fresh_snapshot_keeps_published_state() {
        let (t, _) = table();
        t.replace_snapshots(vec![
            snap("a", "m", RoutingState::Healthy, 0, 0.0, 100_000),
            snap("b", "m", RoutingState::Degraded, 0, 0.0, 100_000),
            snap("c", "m", RoutingState::CircuitOpen, 0, 0.0, 100_000),
            snap("x", "other", RoutingState::Healthy, 0, 0.0, 100_000),
        ]);
        let states: Vec<_> = t.views_for_model("m").iter().map(|v| v.state).collect();
        assert_eq!(
            states,
            [RoutingState::Healthy, RoutingState::Degraded, RoutingState::CircuitOpen]
        );
    }

    #[test]
    fn staleness_degrades_after_15s_and_opens_after_30s() {
        let (t, clock) = table();
        t.replace_snapshots(vec![snap("a", "m", RoutingState::Healthy, 0, 0.0, 100_000)]);
        clock.store(115_000, Ordering::SeqCst);
        assert_eq!(t.state_of("a"), Some(RoutingState::Healthy), "정확히 15s는 아직 정상");
        clock.store(115_001, Ordering::SeqCst);
        assert_eq!(t.state_of("a"), Some(RoutingState::Degraded));
        clock.store(130_000, Ordering::SeqCst);
        assert_eq!(t.state_of("a"), Some(RoutingState::Degraded));
        clock.store(130_001, Ordering::SeqCst);
        assert_eq!(t.state_of("a"), Some(RoutingState::CircuitOpen));
    }

    #[test]
    fn circuit_event_opens_immediately_until_newer_snapshot() {
        let (t, clock) = table();
        t.replace_snapshots(vec![snap("a", "m", RoutingState::Healthy, 0, 0.0, 100_000)]);
        t.apply_circuit_event(CircuitEvent {
            endpoint_id: "a".into(),
            reason: "TDR_EVENT".into(),
            at_unix_ms: 100_500,
        });
        assert_eq!(t.state_of("a"), Some(RoutingState::CircuitOpen));
        // 이벤트 이후 telemetry가 게시한 스냅샷(상태 HEALTHY는 복구 후에만 가능)이 오면 해제.
        clock.store(106_000, Ordering::SeqCst);
        t.replace_snapshots(vec![snap("a", "m", RoutingState::Healthy, 0, 0.0, 106_000)]);
        assert_eq!(t.state_of("a"), Some(RoutingState::Healthy));
    }

    #[test]
    fn event_before_snapshot_arrives_still_applies() {
        let (t, _) = table();
        t.apply_circuit_event(CircuitEvent {
            endpoint_id: "a".into(),
            reason: "r".into(),
            at_unix_ms: 100_500,
        });
        t.replace_snapshots(vec![snap("a", "m", RoutingState::Healthy, 0, 0.0, 100_000)]);
        assert_eq!(t.state_of("a"), Some(RoutingState::CircuitOpen));
    }

    #[test]
    fn expired_key_removes_endpoint() {
        let (t, _) = table();
        t.replace_snapshots(vec![snap("a", "m", RoutingState::Healthy, 0, 0.0, 100_000)]);
        t.replace_snapshots(vec![]);
        assert!(t.views_for_model("m").is_empty());
        assert_eq!(t.state_of("a"), None);
    }
}
