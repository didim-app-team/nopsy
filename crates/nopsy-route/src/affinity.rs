//! AGG `chat` Prefix-Affinity 키 계산 (ARCHITECTURE.md §3.5).

use serde_json::Value;

/// 정렬 후 이 바이트 수 미만이면 친화성을 쓰지 않는다.
pub const MIN_PREFIX_BYTES: usize = 64;
/// `ApproxTokenEstimator`와 같은 토큰 환산(바이트/3).
const BYTES_PER_TOKEN: usize = 3;

pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn text_of(content: &Value, out: &mut String) {
    match content {
        Value::String(s) => out.push_str(s),
        Value::Array(parts) => {
            for p in parts {
                // 이미지·오디오 파트는 제외하고 텍스트 파트만 쓴다.
                if p.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = p.get("text").and_then(Value::as_str)
                {
                    out.push_str(t);
                }
            }
        }
        _ => {}
    }
}

/// `tools` 정규화 JSON + 선두 `system`/`developer` 메시지 텍스트를 `sub_block_size` 토큰 경계로 내림 절삭한 앵커.
pub fn aligned_anchor(body: &Value, sub_block_size: Option<u32>) -> Option<Vec<u8>> {
    let mut anchor = String::new();
    if let Some(tools) = body.get("tools").filter(|t| !t.is_null()) {
        anchor.push_str(&tools.to_string());
        anchor.push('\n');
    }
    for m in body.get("messages")?.as_array()? {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        if role != "system" && role != "developer" {
            break;
        }
        anchor.push_str(role);
        anchor.push('\n');
        if let Some(c) = m.get("content") {
            text_of(c, &mut anchor);
        }
        anchor.push('\n');
    }
    let sbs = sub_block_size.unwrap_or(1).max(1) as usize;
    let tokens = anchor.len().div_ceil(BYTES_PER_TOKEN);
    let mut end = (tokens / sbs * sbs * BYTES_PER_TOKEN).min(anchor.len());
    while end > 0 && !anchor.is_char_boundary(end) {
        end -= 1;
    }
    (end >= MIN_PREFIX_BYTES).then(|| anchor.as_bytes()[..end].to_vec())
}

pub fn prefix_hash(body: &Value, sub_block_size: Option<u32>) -> Option<u64> {
    aligned_anchor(body, sub_block_size).map(|a| fnv1a_64(&a))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sys() -> String {
        "You are a helpful assistant for Nopsy. ".repeat(10)
    }

    fn convo(turns: usize) -> Value {
        let mut m = vec![json!({"role":"system","content":sys()})];
        for i in 0..turns {
            m.push(json!({"role":"user","content":format!("question {i}")}));
            if i + 1 < turns {
                m.push(json!({"role":"assistant","content":format!("answer {i}")}));
            }
        }
        json!({"model":"m","messages":m})
    }

    #[test]
    fn fnv1a_known_vectors() {
        assert_eq!(fnv1a_64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn same_across_turns_and_conversations_sharing_system_prompt() {
        let h1 = prefix_hash(&convo(1), Some(128)).unwrap();
        assert_eq!(h1, prefix_hash(&convo(2), Some(128)).unwrap());
        assert_eq!(h1, prefix_hash(&convo(5), Some(128)).unwrap());
    }

    #[test]
    fn different_system_prompt_or_tools_differ() {
        let a = convo(1);
        let mut b = convo(1);
        b["messages"][0]["content"] = json!("Totally different system prompt. ".repeat(12));
        assert_ne!(prefix_hash(&a, Some(8)), prefix_hash(&b, Some(8)));
        let mut c = convo(1);
        c["tools"] = json!([{"type":"function","function":{"name":"f"}}]);
        assert_ne!(prefix_hash(&a, Some(8)), prefix_hash(&c, Some(8)));
    }

    #[test]
    fn short_or_missing_system_prompt_has_no_affinity() {
        assert!(prefix_hash(&json!({"messages":[{"role":"user","content":"hi"}]}), Some(1)).is_none());
        assert!(
            prefix_hash(
                &json!({"messages":[{"role":"system","content":""},{"role":"user","content":"hi"}]}),
                None
            )
            .is_none()
        );
        assert!(prefix_hash(&json!({"prompt":"x"}), None).is_none());
    }

    #[test]
    fn aligns_down_to_sub_block_boundary() {
        // 앵커 길이(바이트)가 달라도 같은 블록 경계 안이면 같은 해시가 된다.
        let base = "x".repeat(300);
        let a = json!({"messages":[{"role":"system","content":format!("{base}A")}]});
        let b = json!({"messages":[{"role":"system","content":format!("{base}AB")}]});
        // 길이 = "system\n" 7 + 301 + 1(개행) = 309 → 103토큰, sbs=64 → 64토큰 = 192바이트까지만 해시.
        assert_eq!(prefix_hash(&a, Some(64)), prefix_hash(&b, Some(64)));
        // 정렬 없이(sbs=1)는 끝부분 차이가 해시에 반영된다.
        assert_ne!(prefix_hash(&a, Some(1)), prefix_hash(&b, Some(1)));
    }

    #[test]
    fn image_parts_are_excluded_and_multibyte_is_safe() {
        let text = "안녕하세요 ".repeat(30);
        let with_img = json!({"messages":[{"role":"system","content":[
            {"type":"text","text":text},
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}
        ]}]});
        let without = json!({"messages":[{"role":"system","content":[{"type":"text","text":text}]}]});
        assert_eq!(prefix_hash(&with_img, Some(7)), prefix_hash(&without, Some(7)));
        assert!(prefix_hash(&without, Some(7)).is_some());
    }
}
