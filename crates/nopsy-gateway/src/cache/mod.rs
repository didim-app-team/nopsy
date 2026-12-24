//! M4.1 L1(`moka`)·L2(`Valkey`) Exact 캐시. 설계: `DESIGN.md`, 계약: ARCHITECTURE.md §3.3.

#[cfg(feature = "ml-onnx")]
pub mod onnx_embed;
pub mod policy;
pub mod record;
pub mod semantic;
pub mod store;

use serde::Deserialize;

fn d_l1_bytes() -> u64 {
    64 * 1024 * 1024
}
fn d_l1_ttl() -> u64 {
    300
}
fn d_l2_ttl() -> u64 {
    3600
}
fn d_max_resp() -> usize {
    262_144
}
fn d_version() -> String {
    "v1".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct CacheSettings {
    #[serde(default = "d_l1_bytes")]
    pub l1_max_bytes: u64,
    #[serde(default = "d_l1_ttl")]
    pub l1_ttl_secs: u64,
    #[serde(default = "d_l2_ttl")]
    pub l2_ttl_secs: u64,
    #[serde(default = "d_max_resp")]
    pub max_cacheable_response_bytes: usize,
    /// 이 값을 넘는 `temperature`(또는 미지정)는 캐시하지 않는다.
    #[serde(default)]
    pub cache_max_temperature: f64,
    #[serde(default = "d_version")]
    pub guard_policy_version: String,
    /// L3 시맨틱 캐시(선택). `ml-onnx` feature와 `valkey_url`이 필요하다.
    #[serde(default)]
    pub semantic: Option<semantic::SemanticConfig>,
}

impl Default for CacheSettings {
    fn default() -> Self {
        serde_yaml::from_str("{}").expect("defaults")
    }
}
