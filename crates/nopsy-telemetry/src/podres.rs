//! Kubelet PodResources 기반 Pod ↔ NPU 장치 할당 조회.

use std::path::PathBuf;

use async_trait::async_trait;
use hyper_util::rt::TokioIo;
use nopsy_proto::podresources as pb;
use pb::pod_resources_lister_client::PodResourcesListerClient;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

pub const DEFAULT_RESOURCE_NAME: &str = "rebellions.ai/npu";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodAllocation {
    pub namespace: String,
    pub pod: String,
    /// RSMD 장치 `uuid` 또는 `name`(`rbln0`)과 매칭되는 ID.
    pub device_ids: Vec<String>,
}

#[async_trait]
pub trait AllocationSource: Send + Sync {
    async fn allocations(&self) -> anyhow::Result<Vec<PodAllocation>>;
}

/// CDI 이름(`vendor/class=<id>`)에서 ID를 꺼낸다. `=`가 없으면 전체를 ID로 본다.
fn cdi_device_id(name: &str) -> &str {
    name.rsplit_once('=').map_or(name, |(_, id)| id)
}

pub fn allocations_from_response(resp: &pb::ListPodResourcesResponse, resource_name: &str) -> Vec<PodAllocation> {
    let mut out = Vec::new();
    for pod in &resp.pod_resources {
        let mut ids = Vec::new();
        for c in &pod.containers {
            for d in c.devices.iter().filter(|d| d.resource_name == resource_name) {
                ids.extend(d.device_ids.iter().cloned());
            }
            for dr in &c.dynamic_resources {
                for cr in &dr.claim_resources {
                    ids.extend(
                        cr.cdi_devices
                            .iter()
                            .filter(|d| d.name.contains(resource_name.split('/').next().unwrap_or("")))
                            .map(|d| cdi_device_id(&d.name).to_string()),
                    );
                }
            }
        }
        if !ids.is_empty() {
            out.push(PodAllocation {
                namespace: pod.namespace.clone(),
                pod: pod.name.clone(),
                device_ids: ids,
            });
        }
    }
    out
}

pub struct KubeletPodResources {
    client: PodResourcesListerClient<Channel>,
    resource_name: String,
}

impl KubeletPodResources {
    /// UDS(`/var/lib/kubelet/pod-resources/kubelet.sock`)에 지연 연결한다.
    pub fn connect_uds(path: impl Into<PathBuf>, resource_name: &str) -> anyhow::Result<Self> {
        let path: PathBuf = path.into();
        let channel =
            Endpoint::try_from("http://[::]:50051")?.connect_with_connector_lazy(service_fn(move |_: Uri| {
                let path = path.clone();
                async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
            }));
        Ok(Self {
            client: PodResourcesListerClient::new(channel),
            resource_name: resource_name.to_string(),
        })
    }
}

#[async_trait]
impl AllocationSource for KubeletPodResources {
    async fn allocations(&self) -> anyhow::Result<Vec<PodAllocation>> {
        let resp = self
            .client
            .clone()
            .list(pb::ListPodResourcesRequest {})
            .await?
            .into_inner();
        Ok(allocations_from_response(&resp, &self.resource_name))
    }
}

/// K8s 없이 설정 파일로 할당을 고정하는 폴백.
pub struct StaticAllocations(pub Vec<PodAllocation>);

#[async_trait]
impl AllocationSource for StaticAllocations {
    async fn allocations(&self) -> anyhow::Result<Vec<PodAllocation>> {
        Ok(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp() -> pb::ListPodResourcesResponse {
        pb::ListPodResourcesResponse {
            pod_resources: vec![
                pb::PodResources {
                    name: "dp-pod".into(),
                    namespace: "nopsy".into(),
                    containers: vec![pb::ContainerResources {
                        name: "vllm".into(),
                        devices: vec![
                            pb::ContainerDevices {
                                resource_name: "rebellions.ai/npu".into(),
                                device_ids: vec!["rbln0".into(), "rbln1".into()],
                            },
                            pb::ContainerDevices {
                                resource_name: "nvidia.com/gpu".into(),
                                device_ids: vec!["gpu0".into()],
                            },
                        ],
                        dynamic_resources: vec![],
                    }],
                },
                pb::PodResources {
                    name: "dra-pod".into(),
                    namespace: "nopsy".into(),
                    containers: vec![pb::ContainerResources {
                        name: "vllm".into(),
                        devices: vec![],
                        dynamic_resources: vec![pb::DynamicResource {
                            class_name: "rbln".into(),
                            claim_name: "c".into(),
                            claim_namespace: "nopsy".into(),
                            claim_resources: vec![pb::ClaimResource {
                                cdi_devices: vec![pb::CdiDevice {
                                    name: "rebellions.ai/npu=uuid-2".into(),
                                }],
                            }],
                        }],
                    }],
                },
                pb::PodResources {
                    name: "other".into(),
                    namespace: "x".into(),
                    containers: vec![],
                },
            ],
        }
    }

    #[test]
    fn maps_device_plugin_and_dra_allocations() {
        let a = allocations_from_response(&resp(), DEFAULT_RESOURCE_NAME);
        assert_eq!(a.len(), 2, "NPU 없는 Pod는 제외");
        assert_eq!(a[0].pod, "dp-pod");
        assert_eq!(a[0].device_ids, ["rbln0", "rbln1"], "다른 리소스는 무시");
        assert_eq!(a[1].device_ids, ["uuid-2"]);
    }
}
