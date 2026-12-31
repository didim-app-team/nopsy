//! 디바이스 판독 · 할당 · Pod 메타 · vLLM 지표를 엔드포인트 스냅샷으로 결합한다.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nopsy_common::{
    AllocatedDevice, ClassifyConfig, DeviceStatus, NpuEndpointHealthSnapshot, RecoveryMachine, ServingRole, classify,
};

use crate::now_ms;
use crate::podres::AllocationSource;
use crate::pods::{PodMeta, PodMetaSource};
use crate::rsmd::{DeviceReading, DeviceSource};
use crate::vllm::{VllmSource, VllmStats};

pub const LABEL_MODEL: &str = "nopsy.ai/model";
pub const LABEL_ROLE: &str = "nopsy.ai/role";
pub const LABEL_MODEL_IMPL: &str = "nopsy.ai/model-impl";
pub const LABEL_PORT: &str = "nopsy.ai/port";

const FAULT_EVENTS: [&str; 3] = ["TDR_EVENT", "CP_EVENT", "RSD_HARD_RESET"];

pub fn default_products() -> HashMap<String, String> {
    [
        ("1020", "RBLN-CA02"),
        ("1021", "RBLN-CA02"),
        ("1120", "RBLN-CA12"),
        ("1121", "RBLN-CA12"),
        ("1150", "RBLN-CA15"),
        ("1220", "RBLN-CA22"),
        ("1221", "RBLN-CA22"),
        ("1250", "RBLN-CA25"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

pub struct CollectorConfig {
    pub node_name: String,
    pub classify: ClassifyConfig,
    pub default_port: u16,
    pub products: HashMap<String, String>,
    /// 이 기간 안의 장애 이벤트만 `last_fault_event`로 본다.
    pub fault_window_ms: u64,
}

impl CollectorConfig {
    pub fn new(node_name: impl Into<String>) -> Self {
        Self {
            node_name: node_name.into(),
            classify: ClassifyConfig::default(),
            default_port: 8000,
            products: default_products(),
            fault_window_ms: 30_000,
        }
    }
}

pub struct Collector {
    cfg: CollectorConfig,
    devices: Arc<dyn DeviceSource>,
    allocs: Arc<dyn AllocationSource>,
    pods: Arc<dyn PodMetaSource>,
    vllm: Arc<dyn VllmSource>,
    machines: HashMap<String, RecoveryMachine>,
}

impl Collector {
    pub fn new(
        cfg: CollectorConfig,
        devices: Arc<dyn DeviceSource>,
        allocs: Arc<dyn AllocationSource>,
        pods: Arc<dyn PodMetaSource>,
        vllm: Arc<dyn VllmSource>,
    ) -> Self {
        Self {
            cfg,
            devices,
            allocs,
            pods,
            vllm,
            machines: HashMap::new(),
        }
    }

    fn device_view(&self, r: &DeviceReading, last_fault: Option<String>) -> AllocatedDevice {
        AllocatedDevice {
            name: r.name.clone(),
            uuid: r.uuid.clone(),
            status: r.status,
            // RSMD proto에는 P-state/health가 없다(ARCHITECTURE §3.5 대체 규칙).
            rbln_npu_health: None,
            p_state: None,
            temperature_c: r.temperature_c,
            power_watt: r.power_watt,
            memory_used_bytes: r.mem_used_bytes,
            memory_total_bytes: r.mem_total_bytes,
            utilization_pct: r.utilization_pct,
            last_fault_event: last_fault,
        }
    }

    fn snapshot_devices(
        &self,
        ids: &[String],
        readings: &[DeviceReading],
        events: &[crate::rsmd::DeviceEvent],
        now: u64,
    ) -> (Vec<AllocatedDevice>, String) {
        let mut out = Vec::new();
        let mut product = "unknown".to_string();
        for id in ids {
            match readings
                .iter()
                .find(|r| r.name == *id || r.uuid.eq_ignore_ascii_case(id))
            {
                Some(r) => {
                    let fault = events
                        .iter()
                        .filter(|e| e.device == r.name && FAULT_EVENTS.contains(&e.kind.as_str()))
                        .filter(|e| now.saturating_sub(e.at_unix_ms) <= self.cfg.fault_window_ms)
                        .max_by_key(|e| e.at_unix_ms)
                        .map(|e| e.kind.clone());
                    if product == "unknown"
                        && let Some(p) = self.cfg.products.get(&r.dev_id)
                    {
                        product = p.clone();
                    }
                    out.push(self.device_view(r, fault));
                }
                None => out.push(AllocatedDevice {
                    name: id.clone(),
                    uuid: id.clone(),
                    status: DeviceStatus::NotFound,
                    rbln_npu_health: None,
                    p_state: None,
                    temperature_c: 0.0,
                    power_watt: 0.0,
                    memory_used_bytes: 0,
                    memory_total_bytes: 0,
                    utilization_pct: 0.0,
                    last_fault_event: None,
                }),
            }
        }
        (out, product)
    }

    fn is_serving(p: &PodMeta) -> bool {
        p.ready && p.labels.contains_key(LABEL_MODEL)
    }

    pub async fn collect(&mut self) -> anyhow::Result<Vec<NpuEndpointHealthSnapshot>> {
        let node = self.devices.poll().await?;
        let allocs = self.allocs.allocations().await?;
        let pods = self.pods.pods().await?;
        let now = now_ms();

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for pod in pods.iter().filter(|p| Self::is_serving(p)) {
            let ids: Vec<String> = allocs
                .iter()
                .filter(|a| a.namespace == pod.namespace && a.pod == pod.name)
                .flat_map(|a| a.device_ids.iter().cloned())
                .collect();
            let (devices, product) = self.snapshot_devices(&ids, &node.devices, &node.events, now);

            let port = pod
                .labels
                .get(LABEL_PORT)
                .and_then(|p| p.parse().ok())
                .unwrap_or(self.cfg.default_port);
            let backend = format!("http://{}:{}", pod.ip, port);
            let stats = match self.vllm.fetch(&backend).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(pod = %pod.name, error = %e, "vLLM /metrics fetch failed");
                    VllmStats::default()
                }
            };

            let endpoint_id = pod.name.clone();
            let instant = classify(&devices, stats.queue_waiting, &self.cfg.classify, &product);
            let state = self.machines.entry(endpoint_id.clone()).or_default().observe(instant);
            seen.insert(endpoint_id.clone());

            out.push(NpuEndpointHealthSnapshot {
                endpoint_id,
                node_name: self.cfg.node_name.clone(),
                pod_name: pod.name.clone(),
                model_name: pod.labels[LABEL_MODEL].clone(),
                serving_role: pod
                    .labels
                    .get(LABEL_ROLE)
                    .map_or(ServingRole::Agg, |r| ServingRole::parse(r)),
                backend_endpoint: backend,
                npu_product: product,
                model_impl: pod
                    .labels
                    .get(LABEL_MODEL_IMPL)
                    .cloned()
                    .unwrap_or_else(|| "unknown".into()),
                allocated_devices: devices,
                vllm_queue_waiting: stats.queue_waiting,
                vllm_kv_cache_usage_pct: stats.kv_cache_usage_pct,
                routing_state: state,
                weight_multiplier: state.weight_multiplier(),
                updated_at_unix_ms: now,
            });
        }
        self.machines.retain(|k, _| seen.contains(k));
        out.sort_by(|a, b| a.endpoint_id.cmp(&b.endpoint_id));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use nopsy_common::RoutingState;

    use super::*;
    use crate::podres::{PodAllocation, StaticAllocations};
    use crate::pods::StaticPodMeta;
    use crate::rsmd::{DeviceEvent, NodeReading};

    struct FakeDevices(Mutex<NodeReading>);
    #[async_trait]
    impl DeviceSource for FakeDevices {
        async fn poll(&self) -> anyhow::Result<NodeReading> {
            Ok(self.0.lock().unwrap().clone())
        }
    }
    struct FakeVllm(VllmStats);
    #[async_trait]
    impl VllmSource for FakeVllm {
        async fn fetch(&self, _: &str) -> anyhow::Result<VllmStats> {
            Ok(self.0)
        }
    }
    struct FailingVllm;
    #[async_trait]
    impl VllmSource for FailingVllm {
        async fn fetch(&self, _: &str) -> anyhow::Result<VllmStats> {
            anyhow::bail!("down")
        }
    }

    fn reading(name: &str) -> DeviceReading {
        DeviceReading {
            name: name.into(),
            uuid: format!("uuid-{name}"),
            dev_id: "1250".into(),
            status: DeviceStatus::Busy,
            temperature_c: 60.0,
            power_watt: 100.0,
            mem_used_bytes: 1,
            mem_total_bytes: 2,
            utilization_pct: 40.0,
        }
    }

    fn pod(name: &str, ready: bool, labeled: bool) -> PodMeta {
        let mut labels = BTreeMap::new();
        if labeled {
            labels.insert(LABEL_MODEL.into(), "exaone".into());
            labels.insert(LABEL_ROLE.into(), "decode".into());
        }
        PodMeta {
            namespace: "nopsy".into(),
            name: name.into(),
            ip: "10.0.0.1".into(),
            ready,
            labels,
        }
    }

    fn alloc(pod: &str, ids: &[&str]) -> PodAllocation {
        PodAllocation {
            namespace: "nopsy".into(),
            pod: pod.into(),
            device_ids: ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn collector(
        node: NodeReading,
        pods: Vec<PodMeta>,
        allocs: Vec<PodAllocation>,
        vllm: Arc<dyn VllmSource>,
    ) -> Collector {
        Collector::new(
            CollectorConfig::new("node-1"),
            Arc::new(FakeDevices(Mutex::new(node))),
            Arc::new(StaticAllocations(allocs)),
            Arc::new(StaticPodMeta(pods)),
            vllm,
        )
    }

    #[tokio::test]
    async fn only_ready_labeled_pods_become_endpoints_with_metadata() {
        let node = NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![],
        };
        let mut c = collector(
            node,
            vec![
                pod("a", true, true),
                pod("not-ready", false, true),
                pod("unlabeled", true, false),
            ],
            vec![alloc("a", &["rbln0"])],
            Arc::new(FakeVllm(VllmStats {
                queue_waiting: 2,
                kv_cache_usage_pct: 50.0,
            })),
        );
        let snaps = c.collect().await.unwrap();
        assert_eq!(snaps.len(), 1);
        let s = &snaps[0];
        assert_eq!(s.endpoint_id, "a");
        assert_eq!(s.model_name, "exaone");
        assert_eq!(s.serving_role, ServingRole::Decode);
        assert_eq!(s.backend_endpoint, "http://10.0.0.1:8000");
        assert_eq!(s.npu_product, "RBLN-CA25");
        assert_eq!(s.vllm_queue_waiting, 2);
        assert_eq!(s.routing_state, RoutingState::Healthy);
        assert_eq!(s.weight_multiplier, 1.0);
    }

    #[tokio::test]
    async fn recent_fault_event_opens_only_the_owning_pod() {
        let node = NodeReading {
            devices: vec![reading("rbln0"), reading("rbln1"), reading("rbln2"), reading("rbln3")],
            events: vec![DeviceEvent {
                device: "rbln1".into(),
                kind: "TDR_EVENT".into(),
                at_unix_ms: now_ms(),
            }],
        };
        let mut c = collector(
            node,
            vec![pod("a", true, true), pod("b", true, true)],
            vec![alloc("a", &["rbln0", "rbln1"]), alloc("b", &["uuid-rbln2", "rbln3"])],
            Arc::new(FakeVllm(VllmStats::default())),
        );
        let snaps = c.collect().await.unwrap();
        assert_eq!(snaps[0].routing_state, RoutingState::CircuitOpen);
        assert_eq!(
            snaps[0].allocated_devices[1].last_fault_event.as_deref(),
            Some("TDR_EVENT")
        );
        assert_eq!(
            snaps[1].routing_state,
            RoutingState::Healthy,
            "uuid 매칭, 다른 Pod는 영향 없음"
        );
    }

    #[tokio::test]
    async fn stale_event_is_ignored() {
        let node = NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![DeviceEvent {
                device: "rbln0".into(),
                kind: "CP_EVENT".into(),
                at_unix_ms: now_ms() - 31_000,
            }],
        };
        let mut c = collector(
            node,
            vec![pod("a", true, true)],
            vec![alloc("a", &["rbln0"])],
            Arc::new(FakeVllm(VllmStats::default())),
        );
        assert_eq!(c.collect().await.unwrap()[0].routing_state, RoutingState::Healthy);
    }

    #[tokio::test]
    async fn missing_allocated_device_opens_circuit() {
        let node = NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![],
        };
        let mut c = collector(
            node,
            vec![pod("a", true, true)],
            vec![alloc("a", &["rbln0", "rbln9"])],
            Arc::new(FakeVllm(VllmStats::default())),
        );
        let s = &c.collect().await.unwrap()[0];
        assert_eq!(s.routing_state, RoutingState::CircuitOpen);
        assert_eq!(s.allocated_devices[1].status, DeviceStatus::NotFound);
    }

    #[tokio::test]
    async fn queue_pressure_degrades_and_recovery_is_delayed() {
        let node = NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![],
        };
        let mut c = collector(
            node.clone(),
            vec![pod("a", true, true)],
            vec![alloc("a", &["rbln0"])],
            Arc::new(FakeVllm(VllmStats {
                queue_waiting: 100,
                kv_cache_usage_pct: 10.0,
            })),
        );
        let s = c.collect().await.unwrap();
        assert_eq!(
            (s[0].routing_state, s[0].weight_multiplier),
            (RoutingState::Degraded, 0.25)
        );

        // 장애 → 정상 복귀는 6회 연속 정상 후 DEGRADED를 거친다.
        let devices = Arc::new(FakeDevices(Mutex::new(NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![DeviceEvent {
                device: "rbln0".into(),
                kind: "TDR_EVENT".into(),
                at_unix_ms: now_ms(),
            }],
        })));
        let mut c = Collector::new(
            CollectorConfig::new("n"),
            devices.clone(),
            Arc::new(StaticAllocations(vec![alloc("a", &["rbln0"])])),
            Arc::new(StaticPodMeta(vec![pod("a", true, true)])),
            Arc::new(FakeVllm(VllmStats::default())),
        );
        assert_eq!(c.collect().await.unwrap()[0].routing_state, RoutingState::CircuitOpen);
        *devices.0.lock().unwrap() = node;
        for _ in 0..5 {
            assert_eq!(c.collect().await.unwrap()[0].routing_state, RoutingState::CircuitOpen);
        }
        assert_eq!(c.collect().await.unwrap()[0].routing_state, RoutingState::Degraded);
        assert_eq!(c.collect().await.unwrap()[0].routing_state, RoutingState::Healthy);
    }

    #[tokio::test]
    async fn vllm_fetch_failure_does_not_open_circuit() {
        let node = NodeReading {
            devices: vec![reading("rbln0")],
            events: vec![],
        };
        let mut c = collector(
            node,
            vec![pod("a", true, true)],
            vec![alloc("a", &["rbln0"])],
            Arc::new(FailingVllm),
        );
        let s = &c.collect().await.unwrap()[0];
        assert_eq!(s.routing_state, RoutingState::Healthy);
        assert_eq!(s.vllm_queue_waiting, 0);
    }
}
