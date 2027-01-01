use serde::Deserialize;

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

/// 프롬프트 인젝션 ONNX 분류기 설정. 소비자의 `guardrail_ml`과 같다.
#[derive(Debug, Clone, Deserialize)]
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
