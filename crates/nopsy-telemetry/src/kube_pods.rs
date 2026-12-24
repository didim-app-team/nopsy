//! K8s API 기반 `PodMetaSource`: 이 노드에서 실행 중인 서빙 Pod(`nopsy.ai/model` 라벨)만 조회한다.

use async_trait::async_trait;
use k8s_openapi::api::core::v1::Pod;
use kube::api::ListParams;
use kube::{Api, Client};

use crate::pods::{PodMeta, PodMetaSource};

pub struct KubePodMeta {
    api: Api<Pod>,
    node: String,
}

impl KubePodMeta {
    pub fn new(client: Client, node: impl Into<String>) -> Self {
        Self {
            api: Api::all(client),
            node: node.into(),
        }
    }

    fn params(&self) -> ListParams {
        ListParams::default()
            .fields(&format!("spec.nodeName={}", self.node))
            .labels("nopsy.ai/model")
    }
}

/// IP가 아직 없는 Pod은 건너뛴다. 삭제 중이거나 `Ready` 조건이 `True`가 아니면 `ready: false`.
pub fn to_meta(pod: &Pod) -> Option<PodMeta> {
    let status = pod.status.as_ref()?;
    let ip = status.pod_ip.clone().filter(|ip| !ip.is_empty())?;
    let ready = pod.metadata.deletion_timestamp.is_none()
        && status
            .conditions
            .as_ref()
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
    Some(PodMeta {
        namespace: pod.metadata.namespace.clone().unwrap_or_default(),
        name: pod.metadata.name.clone()?,
        ip,
        ready,
        labels: pod.metadata.labels.clone().unwrap_or_default(),
    })
}

#[async_trait]
impl PodMetaSource for KubePodMeta {
    async fn pods(&self) -> anyhow::Result<Vec<PodMeta>> {
        Ok(self
            .api
            .list(&self.params())
            .await?
            .items
            .iter()
            .filter_map(to_meta)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use http::{Request, Response};
    use kube::client::Body;
    use serde_json::{Value, json};

    use super::*;

    fn pod(v: Value) -> Pod {
        serde_json::from_value(v).unwrap()
    }

    fn running(name: &str, ip: Option<&str>, ready: &str) -> Value {
        json!({
            "metadata": {"name": name, "namespace": "nopsy-serving", "labels": {"nopsy.ai/model": "m", "nopsy.ai/role": "agg"}},
            "status": {"podIP": ip, "conditions": [{"type": "Ready", "status": ready}]}
        })
    }

    #[test]
    fn maps_ready_pod_with_labels() {
        let m = to_meta(&pod(running("p1", Some("10.0.0.5"), "True"))).unwrap();
        assert_eq!((m.name.as_str(), m.ip.as_str(), m.ready), ("p1", "10.0.0.5", true));
        assert_eq!(m.namespace, "nopsy-serving");
        assert_eq!(m.labels["nopsy.ai/role"], "agg");
    }

    #[test]
    fn not_ready_terminating_and_ipless_pods() {
        assert!(!to_meta(&pod(running("p", Some("10.0.0.5"), "False"))).unwrap().ready);
        let mut t = running("p", Some("10.0.0.5"), "True");
        t["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
        assert!(!to_meta(&pod(t)).unwrap().ready);
        assert!(to_meta(&pod(running("p", None, "False"))).is_none());
    }

    #[tokio::test]
    async fn lists_only_this_nodes_serving_pods() {
        let (svc, mut handle) = tower_test::mock::pair::<Request<Body>, Response<Body>>();
        let seen: Arc<Mutex<Option<String>>> = Arc::default();
        let s = seen.clone();
        tokio::spawn(async move {
            let (req, send) = handle.next_request().await.unwrap();
            *s.lock().unwrap() = Some(format!("{} {}", req.uri().path(), req.uri().query().unwrap_or("")));
            let body = json!({"apiVersion":"v1","kind":"PodList","metadata":{},"items":[
                running("a", Some("10.0.0.1"), "True"), running("b", None, "False")]});
            send.send_response(Response::new(Body::from(serde_json::to_vec(&body).unwrap())));
        });
        let src = KubePodMeta::new(Client::new(svc, "default"), "node-1");
        let pods = src.pods().await.unwrap();
        assert_eq!(pods.len(), 1);
        assert_eq!(pods[0].name, "a");
        let q = seen.lock().unwrap().clone().unwrap();
        assert!(q.starts_with("/api/v1/pods "), "{q}");
        assert!(q.contains("fieldSelector=spec.nodeName%3Dnode-1"), "{q}");
        assert!(q.contains("labelSelector=nopsy.ai%2Fmodel"), "{q}");
    }
}
