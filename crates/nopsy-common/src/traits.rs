//! 플러그인 trait 경계. 모두 dyn 호환이며 gateway가 `Arc<dyn _>`로 주입한다.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::key::VirtualKey;
use crate::model::{Modality, ModelSpec, Task, VirtualModel};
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
    /// `/v1/models`에 함께 노출할 가상 모델.
    fn virtual_models(&self) -> Vec<VirtualModel> {
        Vec::new()
    }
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

impl GuardrailAction {
    /// 더 강한 판정을 고른다(`Blocked > Redacted > Allow`).
    pub fn merge(self, other: Self) -> Self {
        use GuardrailAction::*;
        match (self, other) {
            (Blocked, _) | (_, Blocked) => Blocked,
            (Redacted, _) | (_, Redacted) => Redacted,
            _ => Allow,
        }
    }
}

/// 텍스트 델타 필터가 한 번 호출에서 돌려주는 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterChunk {
    /// 지금 내보내도 안전한 텍스트(복원·마스킹 적용 후).
    pub text: String,
    /// 시크릿이 감지되어 이후 출력을 중단해야 한다.
    pub blocked: bool,
    /// 이번 호출에서 새 PII가 마스킹되었다.
    pub redacted: bool,
}

/// 청크 경계에 걸친 민감 문자열을 Hold-back으로 처리하는 스트림 단위 출력 필터.
pub trait TextFilter: Send {
    fn feed(&mut self, delta: &str) -> FilterChunk;
    /// 스트림 종료 시 보류 중인 텍스트를 모두 내보낸다.
    fn finish(&mut self) -> FilterChunk;
}

/// 입력 검사 결과가 만든 요청 단위 출력 가드(예: Vault). 모든 필터가 사라지면 자원이 소거된다.
pub trait OutputGuard: Send + Sync {
    /// 선택지(choice)·필드마다 독립된 Hold-back 상태를 가진 필터를 만든다.
    fn text_filter(&self) -> Box<dyn TextFilter>;
}

pub struct InputVerdict {
    pub action: GuardrailAction,
    /// 감사 로그용 스캐너 이름(원문 없음).
    pub triggered: Vec<&'static str>,
    pub output: Option<Arc<dyn OutputGuard>>,
    /// ML 인젝션 분류기 점수(미사용·실패 시 `None`).
    pub ml_score: Option<f32>,
    /// 입력 검사에 걸린 시간(마이크로초).
    pub scan_latency_us: u64,
}

impl InputVerdict {
    pub fn allow() -> Self {
        Self {
            action: GuardrailAction::Allow,
            triggered: Vec::new(),
            output: None,
            ml_score: None,
            scan_latency_us: 0,
        }
    }
}

#[async_trait]
pub trait GuardrailEngine: Send + Sync {
    /// 입력을 검사·정화(가명화·제거)한다. `Blocked`이면 업스트림으로 보내지 않는다.
    async fn check_input(&self, req: &mut CanonicalRequest) -> InputVerdict;
}

// ---------- CacheStore ----------

#[async_trait]
pub trait CacheStore: Send + Sync {
    async fn get(&self, key: &str) -> Option<Bytes>;
    async fn put(&self, key: &str, value: Bytes, ttl_secs: u64);
}

// ---------- L3 시맨틱 캐시 (ARCHITECTURE.md §3.3) ----------

/// L3 벡터 엔트리(응답 본문은 `response_ref`가 가리키는 `CacheStore`에 있다).
#[derive(Debug, Clone, PartialEq)]
pub struct VectorEntry {
    pub namespace_hash: String,
    pub model_alias: String,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub response_ref: String,
    pub embedding: Vec<f32>,
}

/// 코사인 유사도 기반 근접 검색 저장소. 구현체는 벤치마크로 교체할 수 있다(ROADMAP §3).
#[async_trait]
pub trait VectorStore: Send + Sync {
    async fn upsert(&self, entry: VectorEntry);
    /// `namespace_hash` 일치 + `expires_at_unix_ms > now_ms` + 유사도 `>= min_similarity` 중 가장 유사한 `response_ref`.
    async fn search(&self, namespace_hash: &str, query: &[f32], min_similarity: f32, now_ms: u64) -> Option<String>;
    /// `response_ref`를 가진 엔트리를 모두 제거한다(만료 본문 정리).
    async fn delete(&self, response_ref: &str);
}

#[async_trait]
pub trait Embedder: Send + Sync {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String>;
}

/// 항상 `Allow`하는 가드레일 (M3 이전 기본값).
pub struct AllowAllGuardrail;

#[async_trait]
impl GuardrailEngine for AllowAllGuardrail {
    async fn check_input(&self, _req: &mut CanonicalRequest) -> InputVerdict {
        InputVerdict::allow()
    }
}
