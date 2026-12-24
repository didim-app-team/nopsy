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
    /// 지정하면 Kubelet 대신 정적 Pod·할당을 쓴다(비-K8s 환경). K8s Pod 조회는 operator 마일스톤(M5.2)에서 추가.
    #[serde(default)]
    pub static_pods: Option<Vec<StaticPod>>,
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
