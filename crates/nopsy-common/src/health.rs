//! `NpuEndpointHealthSnapshot` 스키마와 판정 규칙 (ARCHITECTURE.md §3.5).
//! `telemetry`가 생산하고 `gateway`가 소비한다.

use serde::{Deserialize, Serialize};

/// 스냅샷 키 접두사. 전체 키는 `nopsy:health:endpoint:{endpoint_id}`.
pub const HEALTH_KEY_PREFIX: &str = "nopsy:health:endpoint:";
pub const HEALTH_TTL_SECS: u64 = 30;
pub const CIRCUIT_CHANNEL: &str = "nopsy:events:circuit";

/// `CIRCUIT_OPEN` 전이 즉시 Pub/Sub으로 발행되는 긴급 이벤트.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitEvent {
    pub endpoint_id: String,
    pub reason: String,
    pub at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RoutingState {
    Healthy,
    Degraded,
    CircuitOpen,
}

impl RoutingState {
    pub fn weight_multiplier(self) -> f32 {
        match self {
            RoutingState::Healthy => 1.0,
            RoutingState::Degraded => 0.25,
            RoutingState::CircuitOpen => 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServingRole {
    #[default]
    Agg,
    Prefill,
    Decode,
}

impl ServingRole {
    pub fn parse(s: &str) -> Self {
        match s {
            "prefill" => ServingRole::Prefill,
            "decode" => ServingRole::Decode,
            _ => ServingRole::Agg,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatus {
    Ready,
    Busy,
    Fault,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AllocatedDevice {
    pub name: String,
    pub uuid: String,
    pub status: DeviceStatus,
    /// 공식 지표: `READY=0`, `BUSY` 포함 나머지 `1`. 차단 조건으로 쓰지 않는다. 없으면 `None`.
    pub rbln_npu_health: Option<u8>,
    /// `P2`/`P4`/`P14`(정상), `P6`(Throttling), ATOM `P10`(Throttling), CR13 `P10`(유휴 또는 스로틀), ATOM `P12`(Abort/Hang). 없으면 `None`.
    pub p_state: Option<String>,
    pub temperature_c: f32,
    pub power_watt: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub utilization_pct: f32,
    /// 최근 `30s` 안에 발생한 `TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET`.
    pub last_fault_event: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NpuEndpointHealthSnapshot {
    pub endpoint_id: String,
    pub node_name: String,
    pub pod_name: String,
    pub model_name: String,
    #[serde(default)]
    pub serving_role: ServingRole,
    pub backend_endpoint: String,
    pub npu_product: String,
    pub model_impl: String,
    pub allocated_devices: Vec<AllocatedDevice>,
    pub vllm_queue_waiting: u32,
    pub vllm_kv_cache_usage_pct: f32,
    pub routing_state: RoutingState,
    pub weight_multiplier: f32,
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct ClassifyConfig {
    pub queue_soft_threshold: u32,
    /// `p_state`가 없을 때 Thermal Throttling으로 간주하는 온도.
    pub throttle_temp_c: f32,
}

impl Default for ClassifyConfig {
    fn default() -> Self {
        Self {
            queue_soft_threshold: 32,
            throttle_temp_c: 85.0,
        }
    }
}

const FAULT_EVENTS: [&str; 3] = ["TDR_EVENT", "CP_EVENT", "RSD_HARD_RESET"];

fn device_open(d: &AllocatedDevice) -> bool {
    matches!(d.status, DeviceStatus::Fault | DeviceStatus::NotFound)
        || d.p_state.as_deref() == Some("P12")
        || d.last_fault_event.as_deref().is_some_and(|e| FAULT_EVENTS.contains(&e))
}

fn device_degraded(d: &AllocatedDevice, cfg: &ClassifyConfig, product: &str) -> bool {
    match d.p_state.as_deref() {
        Some("P6") => true,
        // CR13 P10은 유휴일 수 있어 고온일 때만 스로틀로 본다. ATOM P10은 Thermal Throttling.
        Some("P10") if product.contains("CR13") => d.temperature_c >= cfg.throttle_temp_c,
        Some("P10") => true,
        Some(_) => false,
        None => d.temperature_c >= cfg.throttle_temp_c,
    }
}

/// 한 시점의 즉시 판정. 복구 지연은 `RecoveryMachine`이 담당한다.
/// `rbln_npu_health == 1`은 BUSY를 포함하므로 차단에 쓰지 않는다.
pub fn classify(devices: &[AllocatedDevice], queue_waiting: u32, cfg: &ClassifyConfig, product: &str) -> RoutingState {
    if devices.iter().any(device_open) {
        return RoutingState::CircuitOpen;
    }
    // 할당 디바이스를 식별하지 못한 Pod는 차단하지 않고 감쇠한다.
    if devices.is_empty()
        || queue_waiting > cfg.queue_soft_threshold
        || devices.iter().any(|d| device_degraded(d, cfg, product))
    {
        return RoutingState::Degraded;
    }
    RoutingState::Healthy
}

/// 연속 정상 스냅샷 `RECOVERY_STREAK`회(`5s` 주기 = `30s`)를 확인해야 `CIRCUIT_OPEN`에서 벗어난다.
pub const RECOVERY_STREAK: u32 = 6;

#[derive(Debug, Clone)]
pub struct RecoveryMachine {
    state: RoutingState,
    healthy_streak: u32,
}

impl Default for RecoveryMachine {
    fn default() -> Self {
        Self {
            state: RoutingState::Healthy,
            healthy_streak: 0,
        }
    }
}

impl RecoveryMachine {
    pub fn state(&self) -> RoutingState {
        self.state
    }

    /// 즉시 판정을 입력받아 게시할 상태를 돌려준다.
    pub fn observe(&mut self, instant: RoutingState) -> RoutingState {
        match (self.state, instant) {
            (_, RoutingState::CircuitOpen) => {
                self.state = RoutingState::CircuitOpen;
                self.healthy_streak = 0;
            }
            (RoutingState::CircuitOpen, RoutingState::Healthy) => {
                self.healthy_streak += 1;
                if self.healthy_streak >= RECOVERY_STREAK {
                    // 곧바로 HEALTHY로 복귀하지 않고 DEGRADED를 거친다.
                    self.state = RoutingState::Degraded;
                    self.healthy_streak = 0;
                }
            }
            (RoutingState::CircuitOpen, RoutingState::Degraded) => self.healthy_streak = 0,
            (_, other) => {
                self.state = other;
                self.healthy_streak = 0;
            }
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str) -> AllocatedDevice {
        AllocatedDevice {
            name: name.into(),
            uuid: format!("uuid-{name}"),
            status: DeviceStatus::Busy,
            rbln_npu_health: Some(0),
            p_state: Some("P2".into()),
            temperature_c: 60.0,
            power_watt: 100.0,
            memory_used_bytes: 1,
            memory_total_bytes: 2,
            utilization_pct: 50.0,
            last_fault_event: None,
        }
    }

    fn cfg() -> ClassifyConfig {
        ClassifyConfig::default()
    }

    #[test]
    fn healthy_when_all_devices_nominal() {
        assert_eq!(
            classify(&[dev("a"), dev("b")], 0, &cfg(), "RBLN-CA25"),
            RoutingState::Healthy
        );
        assert_eq!(RoutingState::Healthy.weight_multiplier(), 1.0);
    }

    #[test]
    fn throttling_or_queue_pressure_degrades() {
        let mut d = dev("a");
        d.p_state = Some("P10".into());
        assert_eq!(classify(&[dev("b"), d], 0, &cfg(), "RBLN-CA25"), RoutingState::Degraded);
        assert_eq!(classify(&[dev("a")], 33, &cfg(), "RBLN-CA25"), RoutingState::Degraded);
        assert_eq!(RoutingState::Degraded.weight_multiplier(), 0.25);
    }

    #[test]
    fn cr13_idle_p10_stays_healthy_until_hot() {
        let mut d = dev("a");
        d.p_state = Some("P10".into());
        d.temperature_c = 40.0;
        assert_eq!(classify(&[d.clone()], 0, &cfg(), "RBLN-CR13"), RoutingState::Healthy);
        d.temperature_c = 90.0;
        assert_eq!(classify(&[d], 0, &cfg(), "RBLN-CR13"), RoutingState::Degraded);
    }

    #[test]
    fn open_conditions() {
        let mut p12 = dev("a");
        p12.p_state = Some("P12".into());
        let mut fault = dev("a");
        fault.status = DeviceStatus::Fault;
        let mut missing = dev("a");
        missing.status = DeviceStatus::NotFound;
        let mut health = dev("a");
        health.rbln_npu_health = Some(1);
        let mut tdr = dev("a");
        tdr.last_fault_event = Some("TDR_EVENT".into());
        for d in [p12, fault, missing, tdr] {
            assert_eq!(
                classify(&[dev("ok"), d], 0, &cfg(), "RBLN-CA25"),
                RoutingState::CircuitOpen
            );
        }
        assert_eq!(
            classify(&[dev("ok"), health], 0, &cfg(), "RBLN-CA25"),
            RoutingState::Healthy,
            "BUSY도 health=1이므로 차단하지 않는다"
        );
        assert_eq!(RoutingState::CircuitOpen.weight_multiplier(), 0.0);
    }

    #[test]
    fn missing_p_state_falls_back_to_temperature() {
        let mut hot = dev("a");
        hot.p_state = None;
        hot.rbln_npu_health = None;
        hot.temperature_c = 90.0;
        assert_eq!(classify(&[hot.clone()], 0, &cfg(), "RBLN-CA25"), RoutingState::Degraded);
        hot.temperature_c = 70.0;
        assert_eq!(classify(&[hot], 0, &cfg(), "RBLN-CA25"), RoutingState::Healthy);
    }

    #[test]
    fn pod_without_devices_is_degraded_not_open() {
        assert_eq!(classify(&[], 0, &cfg(), "RBLN-CA25"), RoutingState::Degraded);
    }

    #[test]
    fn recovery_needs_six_consecutive_healthy_then_goes_through_degraded() {
        let mut m = RecoveryMachine::default();
        assert_eq!(m.observe(RoutingState::CircuitOpen), RoutingState::CircuitOpen);
        for _ in 0..5 {
            assert_eq!(m.observe(RoutingState::Healthy), RoutingState::CircuitOpen);
        }
        assert_eq!(
            m.observe(RoutingState::Healthy),
            RoutingState::Degraded,
            "6번째에 DEGRADED"
        );
        assert_eq!(m.observe(RoutingState::Healthy), RoutingState::Healthy);
    }

    #[test]
    fn interruption_resets_recovery_streak() {
        let mut m = RecoveryMachine::default();
        m.observe(RoutingState::CircuitOpen);
        for _ in 0..5 {
            m.observe(RoutingState::Healthy);
        }
        m.observe(RoutingState::Degraded);
        for _ in 0..5 {
            assert_eq!(m.observe(RoutingState::Healthy), RoutingState::CircuitOpen);
        }
        m.observe(RoutingState::CircuitOpen);
        for _ in 0..5 {
            assert_eq!(m.observe(RoutingState::Healthy), RoutingState::CircuitOpen);
        }
    }

    #[test]
    fn healthy_degraded_flip_is_immediate_outside_open() {
        let mut m = RecoveryMachine::default();
        assert_eq!(m.observe(RoutingState::Degraded), RoutingState::Degraded);
        assert_eq!(m.observe(RoutingState::Healthy), RoutingState::Healthy);
    }

    #[test]
    fn snapshot_json_matches_contract_shape() {
        let s = NpuEndpointHealthSnapshot {
            endpoint_id: "ep-vllm-atom-0".into(),
            node_name: "n".into(),
            pod_name: "p".into(),
            model_name: "exaone-3.5-32b".into(),
            serving_role: ServingRole::Agg,
            backend_endpoint: "http://10.0.0.1:8000".into(),
            npu_product: "RBLN-CA25".into(),
            model_impl: "transformers".into(),
            allocated_devices: vec![dev("rbln0")],
            vllm_queue_waiting: 3,
            vllm_kv_cache_usage_pct: 54.2,
            routing_state: RoutingState::CircuitOpen,
            weight_multiplier: 0.0,
            updated_at_unix_ms: 1,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["routing_state"], "CIRCUIT_OPEN");
        assert_eq!(v["serving_role"], "agg");
        assert_eq!(v["allocated_devices"][0]["status"], "busy");
        let back: NpuEndpointHealthSnapshot = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
    }
}
