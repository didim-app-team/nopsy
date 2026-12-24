use std::collections::BTreeMap;

use serde::Deserialize;

use crate::podres::PodAllocation;
use crate::pods::PodMeta;

fn default_rsmd() -> String {
    "http://127.0.0.1:50051".into()
}
fn default_socket() -> String {
    "/var/lib/kubelet/pod-resources/kubelet.sock".into()
}
fn default_resource() -> String {
    crate::podres::DEFAULT_RESOURCE_NAME.into()
}
fn default_interval() -> u64 {
    5
}
fn default_metrics() -> String {
    "0.0.0.0:9400".into()
}

#[derive(Debug, Deserialize)]
pub struct StaticPod {
    pub namespace: String,
    pub name: String,
    pub ip: String,
    #[serde(default = "default_true")]
    pub ready: bool,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// 정적 매핑 폴백: 이 Pod에 할당된 장치(`rbln0` 또는 UUID).
    #[serde(default)]
    pub devices: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// `telemetry.yaml`
#[derive(Debug, Deserialize)]
pub struct TelemetryConfig {
    pub node_name: String,
    #[serde(default = "default_rsmd")]
    pub rsmd_endpoint: String,
    #[serde(default = "default_metrics")]
    pub metrics_listen: String,
    #[serde(default)]
    pub valkey_url: Option<String>,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_socket")]
    pub podresources_socket: String,
    #[serde(default = "default_resource")]
    pub resource_name: String,
    /// 지정하면 K8s API 대신 정적 Pod 메타·할당을 쓴다(비-K8s 환경·테스트). 생략하면 K8s API(`KubePodMeta`) + Kubelet PodResources.
    #[serde(default)]
    pub static_pods: Option<Vec<StaticPod>>,
}

impl TelemetryConfig {
    /// DaemonSet은 `NODE_NAME`(downward API)으로 노드 이름을 주입한다. 비어 있지 않으면 설정값을 덮어쓴다.
    pub fn with_node_name_override(mut self, env: Option<String>) -> Self {
        if let Some(n) = env.filter(|n| !n.is_empty()) {
            self.node_name = n;
        }
        self
    }
}

impl StaticPod {
    pub fn meta(&self) -> PodMeta {
        PodMeta {
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            ip: self.ip.clone(),
            ready: self.ready,
            labels: self.labels.clone(),
        }
    }

    pub fn allocation(&self) -> PodAllocation {
        PodAllocation {
            namespace: self.namespace.clone(),
            pod: self.name.clone(),
            device_ids: self.devices.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_name_env_overrides_only_when_non_empty() {
        let c: TelemetryConfig = serde_yaml::from_str("node_name: \"\"\n").unwrap();
        assert_eq!(c.with_node_name_override(Some("n9".into())).node_name, "n9");
        let c: TelemetryConfig = serde_yaml::from_str("node_name: n1\n").unwrap();
        assert_eq!(c.with_node_name_override(Some(String::new())).node_name, "n1");
        let c: TelemetryConfig = serde_yaml::from_str("node_name: n1\n").unwrap();
        assert_eq!(c.with_node_name_override(None).node_name, "n1");
    }

    #[test]
    fn parses_minimal_and_static_config() {
        let c: TelemetryConfig = serde_yaml::from_str("node_name: n1\n").unwrap();
        assert_eq!(
            (c.interval_secs, c.rsmd_endpoint.as_str()),
            (5, "http://127.0.0.1:50051")
        );
        assert!(c.static_pods.is_none());
        let c: TelemetryConfig = serde_yaml::from_str(
            "node_name: n1\nstatic_pods:\n  - {namespace: ns, name: p, ip: 1.2.3.4, labels: {nopsy.ai/model: m}, devices: [rbln0]}\n",
        )
        .unwrap();
        let p = &c.static_pods.unwrap()[0];
        assert!(p.ready);
        assert_eq!(p.allocation().device_ids, ["rbln0"]);
        assert_eq!(p.meta().labels["nopsy.ai/model"], "m");
    }
}
