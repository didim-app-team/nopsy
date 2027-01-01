use std::collections::BTreeSet;

use serde_json::Value;

use crate::model::{Modality, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    OpenAiChat,
    OpenAiEmbeddings,
    OpenAiRerank,
    OpenAiAudio,
    OllamaChat,
    OllamaGenerate,
    OllamaEmbed,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::OpenAiChat => "openai_chat",
            Protocol::OpenAiEmbeddings => "openai_embeddings",
            Protocol::OpenAiRerank => "openai_rerank",
            Protocol::OpenAiAudio => "openai_audio",
            Protocol::OllamaChat => "ollama_chat",
            Protocol::OllamaGenerate => "ollama_generate",
            Protocol::OllamaEmbed => "ollama_embed",
        }
    }
}

/// 감사 로그(`AuditRecord.routing`, ARCHITECTURE.md §3.4)에 실리는 라우팅 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct RoutingInfo {
    pub requested_model: String,
    pub resolved_model: String,
    pub route_rule: Option<String>,
    pub fallback_attempts: u32,
    pub endpoint_id: Option<String>,
    pub npu_family: Option<String>,
    pub routing_mode: Option<String>,
    pub prefix_hash: Option<String>,
}

/// 인그레스 프로토콜과 무관한 내부 정규화 요청.
#[derive(Debug, Clone)]
pub struct CanonicalRequest {
    pub request_id: String,
    pub protocol: Protocol,
    pub task: Task,
    /// 클라이언트가 요청한 모델 이름(가상 모델 포함).
    pub model: String,
    pub stream: bool,
    /// OpenAI 형태 JSON 본문. STT는 텍스트 필드(`model`, `prompt` 등)만 담는다(파일 바이트 제외).
    pub body: Value,
    /// 텍스트를 제외한 입력 모달리티.
    pub input_modalities: BTreeSet<Modality>,
    /// STT 업로드 파일 크기(바이트). 토큰 추정용이며 다른 태스크는 `None`.
    pub audio_bytes: Option<u64>,
    /// 인증된 키의 테넌트. 라우팅 규칙(`tenant_ids`)과 캐시 네임스페이스가 사용한다.
    pub tenant_id: String,
    /// `x-nopsy-route-hint` 헤더 값.
    pub route_hint: Option<String>,
    /// 키의 `vault_roundtrip`. `false`면 가명화·복원·ML을 생략하고 남은 PII는 차단한다.
    pub vault_roundtrip: bool,
}

/// JSON 안의 `image_url` / `input_audio` 파트를 재귀 탐지한다 (text는 제외).
pub fn detect_modalities(v: &Value) -> BTreeSet<Modality> {
    let mut out = BTreeSet::new();
    walk(v, &mut out);
    out
}

fn walk(v: &Value, out: &mut BTreeSet<Modality>) {
    match v {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image_url") || map.contains_key("image_url") {
                out.insert(Modality::Image);
            }
            if map.get("type").and_then(Value::as_str) == Some("input_audio") || map.contains_key("input_audio") {
                out.insert(Modality::Audio);
            }
            if map
                .get("images")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
            {
                out.insert(Modality::Image);
            }
            map.values().for_each(|c| walk(c, out));
        }
        Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_only_has_no_extra_modalities() {
        let v = json!({"messages":[{"role":"user","content":"hi"}]});
        assert!(detect_modalities(&v).is_empty());
    }

    #[test]
    fn detects_image_url_part() {
        let v = json!({"messages":[{"role":"user","content":[
            {"type":"text","text":"x"},
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}]});
        assert_eq!(detect_modalities(&v), BTreeSet::from([Modality::Image]));
    }

    #[test]
    fn detects_audio_and_ollama_images() {
        let v = json!({"a":[{"type":"input_audio","input_audio":{}}],"images":["AA=="]});
        assert_eq!(
            detect_modalities(&v),
            BTreeSet::from([Modality::Audio, Modality::Image])
        );
    }
}
