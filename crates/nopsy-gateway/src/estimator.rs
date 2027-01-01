use nopsy_common::{CanonicalRequest, Task, TokenEstimator};
use serde_json::Value;

/// 이미지 1장 보수적 상한: `max_pixels(4194304) / 784` (ARCHITECTURE.md §3.9). 헤더 기반 정밀화는 M3.3.
pub const IMAGE_TOKENS: u64 = 5350;
const AUDIO_BYTES_PER_TOKEN: u64 = 160;
/// JSON 구조 키(문자열 값이어도 프롬프트가 아님).
const SKIP_KEYS: [&str; 5] = ["model", "role", "type", "encoding_format", "tool_choice"];

pub struct ApproxTokenEstimator;

fn text_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(3)
}

/// 문자열 리프의 UTF-8 바이트 합과 이미지 개수를 센다.
fn scan(v: &Value, bytes: &mut usize, images: &mut u64) {
    match v {
        Value::String(s) => *bytes += s.len(),
        Value::Array(a) => a.iter().for_each(|c| scan(c, bytes, images)),
        Value::Object(m) => {
            if m.contains_key("image_url") {
                *images += 1;
                return;
            }
            for (k, c) in m {
                if !SKIP_KEYS.contains(&k.as_str()) {
                    scan(c, bytes, images);
                }
            }
        }
        _ => {}
    }
}

impl TokenEstimator for ApproxTokenEstimator {
    fn estimate_input_tokens(&self, req: &CanonicalRequest) -> u64 {
        let (mut bytes, mut images) = (0usize, 0u64);
        scan(&req.body, &mut bytes, &mut images);
        let audio = match req.task {
            Task::AudioTranscription => req.audio_bytes.unwrap_or(0).div_ceil(AUDIO_BYTES_PER_TOKEN),
            _ => 0,
        };
        text_tokens(bytes) + images * IMAGE_TOKENS + audio
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nopsy_common::Protocol;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn req(task: Task, body: Value, audio_bytes: Option<u64>) -> CanonicalRequest {
        CanonicalRequest {
            request_id: "r".into(),
            protocol: Protocol::OpenAiChat,
            task,
            model: "m".into(),
            stream: false,
            body,
            input_modalities: BTreeSet::new(),
            audio_bytes,
            tenant_id: String::new(),
            route_hint: None,
            vault_roundtrip: true,
        }
    }

    #[test]
    fn chat_counts_text_bytes_ignoring_structure_keys() {
        let r = req(
            Task::Chat,
            json!({"model":"m","messages":[{"role":"user","content":"abcdef"}]}),
            None,
        );
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&r), 2);
    }

    #[test]
    fn korean_is_counted_by_utf8_bytes() {
        // "안녕" = 6바이트 → 2토큰
        let r = req(Task::Chat, json!({"messages":[{"role":"user","content":"안녕"}]}), None);
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&r), 2);
    }

    #[test]
    fn images_add_fixed_conservative_tokens_and_skip_data_uri_bytes() {
        let r = req(
            Task::Chat,
            json!({"messages":[{"role":"user","content":[
                {"type":"text","text":"abc"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]}),
            None,
        );
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&r), 1 + IMAGE_TOKENS);
    }

    #[test]
    fn embedding_and_rerank_count_inputs_only() {
        let e = req(
            Task::Embedding,
            json!({"model":"m","input":["abc","def"],"encoding_format":"float"}),
            None,
        );
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&e), 2);
        let r = req(
            Task::Rerank,
            json!({"model":"m","query":"abc","documents":["abc",{"text":"abc"}],"top_n":2}),
            None,
        );
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&r), 3);
    }

    #[test]
    fn audio_uses_file_size() {
        let r = req(Task::AudioTranscription, json!({"model":"w","prompt":""}), Some(1600));
        assert_eq!(ApproxTokenEstimator.estimate_input_tokens(&r), 10);
    }
}
