use serde::{Deserialize, Serialize};

/// 모델·가상 모델이 선언하는 단일 태스크 (ARCHITECTURE.md §1.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    #[default]
    Chat,
    Embedding,
    Rerank,
    AudioTranscription,
}

impl Task {
    pub fn as_str(self) -> &'static str {
        match self {
            Task::Chat => "chat",
            Task::Embedding => "embedding",
            Task::Rerank => "rerank",
            Task::AudioTranscription => "audio_transcription",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MmLimits {
    pub max_images: u32,
    pub max_image_bytes: u64,
    pub max_pixels: u64,
}

fn default_modalities() -> Vec<Modality> {
    vec![Modality::Text]
}

/// `models.yaml` 항목 (ARCHITECTURE.md §3.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub name: String,
    #[serde(default)]
    pub task: Task,
    #[serde(default = "default_modalities")]
    pub modalities: Vec<Modality>,
    #[serde(default)]
    pub model_impl: Option<String>,
    pub max_model_len: u32,
    #[serde(default)]
    pub sub_block_size: Option<u32>,
    #[serde(default)]
    pub mm_limits: Option<MmLimits>,
    /// P/D 분리 모델의 `InferencePool` 진입점(Gateway) URL. 있으면 gateway는 Pod를 직접 고르지 않고
    /// 이 URL을 논리 엔드포인트 하나로 취급한다(ARCHITECTURE §3.10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_endpoint: Option<String>,
}

impl ModelSpec {
    pub fn supports_modality(&self, m: Modality) -> bool {
        m == Modality::Text || self.modalities.contains(&m)
    }
}

fn default_tier() -> u32 {
    0
}
fn default_weight() -> u32 {
    1
}
fn default_fallback_attempts() -> u32 {
    2
}

/// 가상 모델이 가리키는 실제 모델 (`tier` 오름차순으로 시도, 같은 `tier`는 `weight` 비율로 하나 선택).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub model: String,
    #[serde(default = "default_tier")]
    pub tier: u32,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

/// 규칙 조건. 지정한 항목은 모두 일치해야 한다(AND).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleWhen {
    #[serde(default)]
    pub min_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_input_tokens: Option<u64>,
    #[serde(default)]
    pub has_tools: Option<bool>,
    #[serde(default)]
    pub has_images: Option<bool>,
    #[serde(default)]
    pub tenant_ids: Option<Vec<String>>,
    #[serde(default)]
    pub route_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    #[serde(default)]
    pub when: RuleWhen,
    pub targets: Vec<Target>,
}

/// `virtual_models.yaml` 항목 (ARCHITECTURE.md §3.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualModel {
    pub name: String,
    #[serde(default)]
    pub task: Task,
    #[serde(default = "default_fallback_attempts")]
    pub max_fallback_attempts: u32,
    #[serde(default)]
    pub rules: Vec<Rule>,
    pub default_targets: Vec<Target>,
}

/// `virtual_models.yaml` 파일 최상위.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualModelsFile {
    #[serde(default)]
    pub virtual_models: Vec<VirtualModel>,
}

/// 카탈로그 + 가상 모델 정합성 검증: 이름 중복, 존재하지 않는 타깃, 이종 `task` 타깃 혼입, 빈 타깃을 거부한다.
pub fn validate_catalog(models: &[ModelSpec], virtuals: &[VirtualModel]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for n in models.iter().map(|m| &m.name).chain(virtuals.iter().map(|v| &v.name)) {
        if !names.insert(n) {
            return Err(format!("duplicate model name `{n}`"));
        }
    }
    for v in virtuals {
        if v.default_targets.is_empty() {
            return Err(format!("virtual model `{}` has no default_targets", v.name));
        }
        let all = v
            .default_targets
            .iter()
            .chain(v.rules.iter().flat_map(|r| r.targets.iter()));
        for t in all {
            let spec = models
                .iter()
                .find(|m| m.name == t.model)
                .ok_or_else(|| format!("virtual model `{}` targets unknown model `{}`", v.name, t.model))?;
            if spec.task != v.task {
                return Err(format!(
                    "virtual model `{}` ({:?}) targets `{}` with task {:?}",
                    v.name, v.task, t.model, spec.task
                ));
            }
        }
        if let Some(r) = v.rules.iter().find(|r| r.targets.is_empty()) {
            return Err(format!("virtual model `{}` rule `{}` has no targets", v.name, r.name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_entry_with_defaults() {
        let spec: ModelSpec = serde_yaml::from_str("name: exaone\nmax_model_len: 32768\n").unwrap();
        assert_eq!(spec.task, Task::Chat);
        assert_eq!(spec.modalities, vec![Modality::Text]);
        assert!(spec.mm_limits.is_none());
    }

    #[test]
    fn parses_vlm_and_stt_entries() {
        let y = "name: qwen3-vl-8b\ntask: chat\nmodalities: [text, image]\nmax_model_len: 262144\n\
                 mm_limits: { max_images: 4, max_image_bytes: 10485760, max_pixels: 4194304 }\n";
        let spec: ModelSpec = serde_yaml::from_str(y).unwrap();
        assert!(spec.supports_modality(Modality::Image));
        assert!(!spec.supports_modality(Modality::Audio));
        assert_eq!(spec.mm_limits.unwrap().max_images, 4);

        let stt: ModelSpec =
            serde_yaml::from_str("name: w\ntask: audio_transcription\nmodalities: [audio]\nmax_model_len: 448\n")
                .unwrap();
        assert_eq!(stt.task, Task::AudioTranscription);
        assert!(stt.supports_modality(Modality::Audio));
    }

    #[test]
    fn rejects_unknown_task() {
        assert!(serde_yaml::from_str::<ModelSpec>("name: x\ntask: image_gen\nmax_model_len: 1\n").is_err());
    }
}
