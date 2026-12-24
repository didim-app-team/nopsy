use std::sync::Arc;

use nopsy_common::{EndpointRouter, GuardrailEngine, KeyStore, ModelRouter, QuotaLimiter, TokenEstimator};

use crate::audit::{AuditSink, NoopAudit};
use crate::cache::semantic::SemanticCache;
use crate::cache::store::TieredCache;
use crate::estimator::ApproxTokenEstimator;
use crate::media::MediaPolicy;
use crate::metrics::Metrics;
use crate::quota::NoopQuota;

pub const DEFAULT_MAX_AUDIO_UPLOAD_BYTES: usize = 26_214_400;
/// JSON 본문 상한: 인라인 `data:` 이미지(`max_images` × `max_image_bytes`의 base64) + 텍스트를 담는다.
pub const DEFAULT_MAX_JSON_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub keys: Arc<dyn KeyStore>,
    pub models: Arc<dyn ModelRouter>,
    pub endpoints: Arc<dyn EndpointRouter>,
    pub guardrail: Arc<dyn GuardrailEngine>,
    pub metrics: Arc<Metrics>,
    pub quota: Arc<dyn QuotaLimiter>,
    pub estimator: Arc<dyn TokenEstimator>,
    pub http: reqwest::Client,
    pub audit: Arc<dyn AuditSink>,
    pub media: Arc<MediaPolicy>,
    /// M4.1 Exact 캐시. `None`이면 조회·적재 없이 판정(MISS/BYPASS)만 헤더에 반영한다.
    pub cache: Option<Arc<TieredCache>>,
    /// M4.2 L3 시맨틱 캐시(`cache`가 있을 때만 쓰인다).
    pub semantic: Option<Arc<SemanticCache>>,
    pub max_audio_upload_bytes: usize,
    pub max_json_body_bytes: usize,
    /// 내부 Ollama 리스너 전용: 무인증 요청을 이 `key_id`로 매핑한다.
    pub default_key_id: Option<String>,
}

impl AppState {
    pub fn new(
        keys: Arc<dyn KeyStore>,
        models: Arc<dyn ModelRouter>,
        endpoints: Arc<dyn EndpointRouter>,
        guardrail: Arc<dyn GuardrailEngine>,
    ) -> Self {
        Self {
            keys,
            models,
            endpoints,
            guardrail,
            metrics: Metrics::new(),
            quota: Arc::new(NoopQuota),
            estimator: Arc::new(ApproxTokenEstimator),
            http: reqwest::Client::new(),
            audit: Arc::new(NoopAudit),
            media: Arc::new(MediaPolicy::default()),
            cache: None,
            semantic: None,
            max_audio_upload_bytes: DEFAULT_MAX_AUDIO_UPLOAD_BYTES,
            max_json_body_bytes: DEFAULT_MAX_JSON_BODY_BYTES,
            default_key_id: None,
        }
    }

    pub fn with_quota(mut self, quota: Arc<dyn QuotaLimiter>) -> Self {
        self.quota = quota;
        self
    }

    pub fn with_media(mut self, media: MediaPolicy) -> Self {
        self.media = Arc::new(media);
        self
    }

    pub fn with_cache(mut self, cache: Arc<TieredCache>) -> Self {
        self.cache = Some(cache);
        self
    }

    pub fn with_semantic(mut self, semantic: Arc<SemanticCache>) -> Self {
        self.semantic = Some(semantic);
        self
    }

    pub fn with_audit(mut self, audit: Arc<dyn AuditSink>) -> Self {
        self.audit = audit;
        self
    }

    pub fn with_default_key(mut self, key_id: impl Into<String>) -> Self {
        self.default_key_id = Some(key_id.into());
        self
    }
}
