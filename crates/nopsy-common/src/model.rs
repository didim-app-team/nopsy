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
}

impl ModelSpec {
    pub fn supports_modality(&self, m: Modality) -> bool {
        m == Modality::Text || self.modalities.contains(&m)
    }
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
