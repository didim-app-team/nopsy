//! 플러그인 trait 경계. 모두 dyn 호환이며 gateway가 `Arc<dyn _>`로 주입한다.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::key::VirtualKey;
use crate::model::{Modality, ModelSpec, Task};
use crate::request::CanonicalRequest;

// ---------- KeyStore ----------

pub trait KeyStore: Send + Sync {
    /// `Authorization: Bearer nopsy_vk_<id>_<secret>` 토큰을 검증한다.
    fn authenticate(&self, bearer_token: &str) -> Option<Arc<VirtualKey>>;
    fn get(&self, key_id: &str) -> Option<Arc<VirtualKey>>;
}

// ---------- TokenEstimator ----------

pub trait TokenEstimator: Send + Sync {
    /// 선차감용 입력 토큰 추정치.
    fn estimate_input_tokens(&self, req: &CanonicalRequest) -> u64;
}

// ---------- QuotaLimiter ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuotaError {
    #[error("rpm limit exceeded")]
    Rpm,
    #[error("tpm limit exceeded")]
    Tpm,
    #[error("max concurrent streams exceeded")]
    Inflight,
    #[error("daily token budget exceeded")]
    DailyBudget,
    /// 쿼터 저장소 장애. Zero-Trust 경계라 fail-closed로 거절한다.
    #[error("quota backend unavailable")]
    Unavailable,
}

impl QuotaError {
    /// 메트릭 `reason` 라벨 및 오류 `code`.
    pub fn reason(self) -> &'static str {
        match self {
            QuotaError::Rpm => "rpm",
            QuotaError::Tpm => "tpm",
            QuotaError::Inflight => "inflight",
            QuotaError::DailyBudget => "daily_budget",
            QuotaError::Unavailable => "unavailable",
        }
    }
}

/// 승인된 요청의 리스. `settle`에서 반납된다.
#[derive(Debug, Clone)]
pub struct Lease {
    pub request_id: String,
    pub prepaid_tokens: u64,
    /// 선차감한 TPM 버킷. 정산은 같은 버킷을 보정한다.
    pub epoch_minute: u64,
}

#[async_trait]
pub trait QuotaLimiter: Send + Sync {
    async fn acquire(
        &self,
        key: &VirtualKey,
        request_id: &str,
        estimated_input_tokens: u64,
    ) -> Result<Lease, QuotaError>;

    /// 요청 종료 시 리스 반납 + 실사용량 정산 + 일 사용량 집계.
    /// `usage = None`이면 정산 없이 리스만 반납(비정상 종료). `cache_hit`이면 토큰은 집계하지 않는다.
    async fn settle(&self, key: &VirtualKey, lease: Lease, resolved_model: &str, usage: Option<Usage>, cache_hit: bool);
}

// ---------- ModelRouter ----------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("model not found: {0}")]
    UnknownModel(String),
    #[error("endpoint task {endpoint:?} does not match model task {model:?}")]
    TaskMismatch { endpoint: Task, model: Task },
    #[error("model does not support input modality {0:?}")]
    UnsupportedModality(Modality),
    #[error("no routing target can serve {0} tokens (input + max_tokens)")]
    ContextLengthExceeded(u64),
}

/// 시도 순서대로 정렬된 후보. 첫 항목이 1순위다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub candidates: Vec<ModelSpec>,
    pub route_rule: Option<String>,
}

pub trait ModelRouter: Send + Sync {
    fn resolve(&self, req: &CanonicalRequest, estimated_input_tokens: u64) -> Result<Resolution, RouteError>;
    /// `/v1/models`, `/api/tags`용 실제 모델 카탈로그.
    fn catalog(&self) -> Vec<ModelSpec>;
}

// ---------- EndpointRouter ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub base_url: String,
    pub pool: String,
}

/// 요청이 끝날 때까지 들고 있는 로컬 in-flight 해제용 가드(드롭 시 해제).
pub type InflightGuard = Box<dyn Send + Sync>;

pub struct Picked {
    pub endpoint: Endpoint,
    pub guard: Option<InflightGuard>,
    /// 감사 로그용 라우팅 방식(`static` | `prefix_affinity` | `least_loaded`).
    pub mode: &'static str,
    pub prefix_hash: Option<u64>,
}

pub trait EndpointRouter: Send + Sync {
    /// 모델의 정상 엔드포인트 중 하나를 고른다. 없으면(전부 차단) `None`.
    fn pick(&self, model: &ModelSpec, req: &CanonicalRequest) -> Option<Picked>;
}

// ---------- GuardrailEngine ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailAction {
    Allow,
    Redacted,
    Blocked,
}

impl GuardrailAction {
    pub fn as_str(self) -> &'static str {
        match self {
            GuardrailAction::Allow => "ALLOW",
            GuardrailAction::Redacted => "REDACTED",
            GuardrailAction::Blocked => "BLOCKED",
        }
    }
}

#[async_trait]
pub trait GuardrailEngine: Send + Sync {
    async fn check_input(&self, req: &mut CanonicalRequest) -> GuardrailAction;
}

// ---------- CacheStore ----------

#[async_trait]
pub trait CacheStore: Send + Sync {
    async fn get(&self, key: &str) -> Option<Bytes>;
    async fn put(&self, key: &str, value: Bytes, ttl_secs: u64);
}

/// 항상 `Allow`하는 가드레일 (M3 이전 기본값).
pub struct AllowAllGuardrail;

#[async_trait]
impl GuardrailEngine for AllowAllGuardrail {
    async fn check_input(&self, _req: &mut CanonicalRequest) -> GuardrailAction {
        GuardrailAction::Allow
    }
}
