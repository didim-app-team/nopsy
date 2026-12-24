//! 서빙 Pod 메타 조회. K8s API 구현은 M5.2에서 추가한다.

use std::collections::BTreeMap;

use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq)]
pub struct PodMeta {
    pub namespace: String,
    pub name: String,
    pub ip: String,
    pub ready: bool,
    pub labels: BTreeMap<String, String>,
}

#[async_trait]
pub trait PodMetaSource: Send + Sync {
    /// 이 노드에서 실행 중인 Pod.
    async fn pods(&self) -> anyhow::Result<Vec<PodMeta>>;
}

pub struct StaticPodMeta(pub Vec<PodMeta>);

#[async_trait]
impl PodMetaSource for StaticPodMeta {
    async fn pods(&self) -> anyhow::Result<Vec<PodMeta>> {
        Ok(self.0.clone())
    }
}
