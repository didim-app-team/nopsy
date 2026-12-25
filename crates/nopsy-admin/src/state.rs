//! `AdminState` 및 시계 추상화.

use std::path::PathBuf;
use std::sync::Arc;

use crate::{
    audit::AdminAuditSink, auth::TokenVerifier, kube_store::KubeStore, monitoring::MonitoringHub, valkey::AdminValkey,
};

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

#[derive(Clone)]
pub struct AdminState {
    pub auth: Arc<TokenVerifier>,
    pub valkey: Arc<dyn AdminValkey>,
    pub kube: KubeStore,
    pub monitoring: Arc<MonitoringHub>,
    pub audit: Arc<dyn AdminAuditSink>,
    pub clock: Clock,
    pub static_dir: Option<PathBuf>,
    pub gateway_config_file: Option<PathBuf>,
}
