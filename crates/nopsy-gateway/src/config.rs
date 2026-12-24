use std::collections::HashMap;

use nopsy_common::{Endpoint, VirtualKey};
use serde::Deserialize;

/// `gateway.yaml`. 모델 카탈로그·키는 별도 파일(`models.yaml`, `keys.yaml`).
#[derive(Debug, Deserialize)]
pub struct GatewayConfig {
    pub listen: String,
    pub keys_file: String,
    pub models_file: String,
    /// 가상 모델 정의(`virtual_models:`). 생략하면 가상 모델 없이 실제 모델만 서빙한다.
    #[serde(default)]
    pub virtual_models_file: Option<String>,
    /// 모델명 → 업스트림 base URL 목록(정적 라우팅). `health_routing: true`이면 쓰지 않는다.
    #[serde(default)]
    pub endpoints: HashMap<String, Vec<String>>,
    /// `true`이면 Valkey의 telemetry 스냅샷으로 엔드포인트를 선택한다(`valkey_url` 필수).
    #[serde(default)]
    pub health_routing: bool,
    /// 인증 없는 `/metrics` 리스너 (ClusterIP/localhost 전용). 생략하면 열지 않는다.
    #[serde(default)]
    pub metrics_listen: Option<String>,
    /// 쿼터·사용량 저장소. 생략하면 쿼터를 적용하지 않는다(개발 모드).
    #[serde(default)]
    pub valkey_url: Option<String>,
    /// 무인증 내부 Ollama 리스너 (ClusterIP/localhost 전용). 생략하면 열지 않는다.
    #[serde(default)]
    pub internal_ollama: Option<InternalOllama>,
    /// 원격 이미지(`https`)를 허용하는 정확히 일치하는 호스트. 비우면 인라인 `data:` URI만 허용한다.
    #[serde(default)]
    pub allowed_image_hosts: Vec<String>,
    /// 감사 로그(NDJSON) 출력 경로. `-`는 stdout. 생략하면 기록하지 않는다.
    #[serde(default)]
    pub audit_log: Option<String>,
    /// Exact 캐시(L1 `moka` + `valkey_url`이 있으면 L2). 생략하면 캐시를 쓰지 않는다.
    #[serde(default)]
    pub cache: Option<crate::cache::CacheSettings>,
    /// 프롬프트 인젝션 ONNX 분류기(`ml-onnx` feature 빌드 필요). 생략하면 정규식 가드레일만 쓴다.
    #[serde(default)]
    pub guardrail_ml: Option<MlSettings>,
}

fn default_threshold() -> f32 {
    0.5
}
fn default_timeout_ms() -> u64 {
    50
}
fn default_threads() -> usize {
    2
}
fn default_queue() -> usize {
    32
}
fn default_true() -> bool {
    true
}
fn default_injection_index() -> usize {
    1
}
fn default_max_tokens() -> usize {
    512
}

#[derive(Debug, Deserialize)]
pub struct MlSettings {
    /// `libonnxruntime` 공유 라이브러리 경로(동적 로드).
    pub onnxruntime_lib: String,
    pub model_path: String,
    pub tokenizer_path: String,
    #[serde(default = "default_threshold")]
    pub threshold: f32,
    /// 대기열 대기 + 추론 예산(ms).
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_threads")]
    pub threads: usize,
    #[serde(default = "default_queue")]
    pub queue: usize,
    /// `false`면 분류기 장애·포화 시 통과시킨다(fail_open).
    #[serde(default = "default_true")]
    pub fail_closed: bool,
    /// 로짓에서 "인젝션" 클래스 인덱스.
    #[serde(default = "default_injection_index")]
    pub injection_index: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: usize,
}

#[derive(Debug, Deserialize)]
pub struct InternalOllama {
    pub listen: String,
    pub default_key_id: String,
}

impl GatewayConfig {
    pub fn endpoint_table(&self) -> Vec<(String, Vec<Endpoint>)> {
        self.endpoints
            .iter()
            .map(|(model, urls)| {
                let eps = urls
                    .iter()
                    .enumerate()
                    .map(|(i, u)| Endpoint {
                        id: format!("{model}-{i}"),
                        base_url: u.clone(),
                        pool: model.clone(),
                    })
                    .collect();
                (model.clone(), eps)
            })
            .collect()
    }
}

pub fn load_keys(path: &str) -> Result<Vec<VirtualKey>, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_yaml::from_str(&s).map_err(|e| format!("{path}: {e}"))
}
