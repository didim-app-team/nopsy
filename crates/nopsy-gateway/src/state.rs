use std::sync::Arc;

use nopsy_common::{EndpointRouter, GuardrailEngine, KeyStore, ModelRouter, QuotaLimiter, TokenEstimator};

use crate::estimator::ApproxTokenEstimator;
use crate::metrics::Metrics;
use crate::quota::NoopQuota;

pub const DEFAULT_MAX_AUDIO_UPLOAD_BYTES: usize = 26_214_400;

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
    pub max_audio_upload_bytes: usize,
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
            max_audio_upload_bytes: DEFAULT_MAX_AUDIO_UPLOAD_BYTES,
            default_key_id: None,
        }
    }

    pub fn with_quota(mut self, quota: Arc<dyn QuotaLimiter>) -> Self {
        self.quota = quota;
        self
    }

    pub fn with_default_key(mut self, key_id: impl Into<String>) -> Self {
        self.default_key_id = Some(key_id.into());
        self
    }
}
