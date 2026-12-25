//! `admin.yaml` 설정 스키마.

use std::path::PathBuf;

use serde::Deserialize;

fn default_listen() -> String {
    "0.0.0.0:8090".into()
}
fn default_namespace() -> String {
    "nopsy-serving".into()
}
fn default_keys_secret() -> String {
    "nopsy-gateway-keys".into()
}
fn default_routing_cm() -> String {
    "nopsy-routing".into()
}
fn default_catalog_cm() -> String {
    "nopsy-model-catalog".into()
}
fn default_placement_specs_cm() -> String {
    "nopsy-placement-specs".into()
}
fn default_scrape_interval_secs() -> u64 {
    5
}
fn default_retention_secs() -> u64 {
    1800
}
fn default_max_circuit_events() -> usize {
    500
}

#[derive(Debug, Clone, Deserialize)]
pub struct AdminConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// SHA-256 hex 다이제스트가 담긴 파일 경로(`nopsy-admin-token` Secret의 `token_sha256`).
    pub token_file: PathBuf,
    #[serde(default = "default_keys_secret")]
    pub keys_secret: String,
    #[serde(default = "default_routing_cm")]
    pub routing_configmap: String,
    #[serde(default = "default_catalog_cm")]
    pub catalog_configmap: String,
    #[serde(default = "default_placement_specs_cm")]
    pub placement_specs_configmap: String,
    #[serde(default)]
    pub gateway_config_file: Option<PathBuf>,
    pub valkey_url: String,
    #[serde(default)]
    pub static_dir: Option<PathBuf>,
    #[serde(default = "default_scrape_interval_secs")]
    pub scrape_interval_secs: u64,
    #[serde(default = "default_retention_secs")]
    pub retention_secs: u64,
    #[serde(default = "default_max_circuit_events")]
    pub max_circuit_events: usize,
    /// 비-K8s 로컬/스모크 환경용 정적 스크레이프 URL 목록(지정 시 Pod 발견 대신 사용).
    #[serde(default)]
    pub gateway_metrics_urls: Vec<String>,
    #[serde(default)]
    pub telemetry_metrics_urls: Vec<String>,
    #[serde(default)]
    pub operator_metrics_urls: Vec<String>,
}
