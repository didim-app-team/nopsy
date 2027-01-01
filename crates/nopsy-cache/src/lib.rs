//! 응답 캐시 정책·Exact/시맨틱 저장. 설계: `DESIGN.md`.

#[cfg(feature = "ml-onnx")]
pub mod onnx_embed;
pub mod policy;
pub mod record;
pub mod semantic;
pub mod store;

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use nopsy_common::GuardrailAction;
use serde::Deserialize;

pub use policy::{CacheProfile, CacheSubject};

/// 캐시 시각 함수. 게이트웨이 `quota::Clock`과 같은 형태다.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

/// 출력 검사 판정을 응답 경로에서 전달하는 공유 핸들. 더 강한 판정만 남는다.
#[derive(Clone, Default)]
pub struct SharedAction(Arc<AtomicU8>);

fn action_code(a: GuardrailAction) -> u8 {
    match a {
        GuardrailAction::Allow => 0,
        GuardrailAction::Redacted => 1,
        GuardrailAction::Blocked => 2,
    }
}

impl SharedAction {
    pub fn merge(&self, a: GuardrailAction) {
        self.0.fetch_max(action_code(a), Ordering::SeqCst);
    }

    pub fn get(&self) -> GuardrailAction {
        match self.0.load(Ordering::SeqCst) {
            0 => GuardrailAction::Allow,
            1 => GuardrailAction::Redacted,
            _ => GuardrailAction::Blocked,
        }
    }
}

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
    /// 이 값을 넘는 `temperature`(또는 미지정)는 캐시하지 않는다. 프로파일 `aura`는 이 한도를 쓰지 않는다.
    #[serde(default)]
    pub cache_max_temperature: f64,
    #[serde(default = "d_version")]
    pub guard_policy_version: String,
    /// 정책 프로파일. 생략하면 `nopsy`.
    #[serde(default)]
    pub profile: CacheProfile,
    /// L3 시맨틱 캐시(선택). `ml-onnx` feature와 `valkey_url`이 필요하다.
    #[serde(default)]
    pub semantic: Option<semantic::SemanticConfig>,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            l1_max_bytes: d_l1_bytes(),
            l1_ttl_secs: d_l1_ttl(),
            l2_ttl_secs: d_l2_ttl(),
            max_cacheable_response_bytes: d_max_resp(),
            cache_max_temperature: 0.0,
            guard_policy_version: d_version(),
            profile: CacheProfile::Nopsy,
            semantic: None,
        }
    }
}
