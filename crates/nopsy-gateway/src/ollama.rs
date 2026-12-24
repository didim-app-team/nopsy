//! Ollama ↔ OpenAI 양방향 변환기 (순수 함수, I/O 없음). ARCHITECTURE.md §3.1.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default()
}

/// Ollama의 `stream` 기본값은 `true`.
pub fn wants_stream(body: &Value) -> bool {
    body.get("stream").and_then(Value::as_bool).unwrap_or(true)
}

fn image_data_uri(b64: &str) -> String {
    if b64.starts_with("data:") {
        return b64.to_string();
    }
    let head: String = b64.chars().take(16).collect();
    let bytes = STANDARD.decode(head.as_bytes()).unwrap_or_default();
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    };
    format!("data:{mime};base64,{b64}")
}

fn with_images(text: &str, images: &[Value]) -> Value {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({"type": "text", "text": text}));
    }
    for img in images.iter().filter_map(Value::as_str) {
        parts.push(json!({"type": "image_url", "image_url": {"url": image_data_uri(img)}}));
    }
    Value::Array(parts)
}

fn convert_message(m: &Value) -> Value {
    let text = m.get("content").and_then(Value::as_str).unwrap_or("");
    let images = m.get("images").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Map::new();
    out.insert("role".into(), m.get("role").cloned().unwrap_or(json!("user")));
    out.insert(
        "content".into(),
        if images.is_empty() {
            json!(text)
        } else {
            with_images(text, &images)
        },
    );
    if let Some(tc) = m.get("tool_calls") {
        out.insert("tool_calls".into(), tc.clone());
    }
    Value::Object(out)
}

/// Ollama `options`·`format`을 OpenAI 샘플링 필드로 옮긴다.
fn apply_options(src: &Value, out: &mut Map<String, Value>) {
    if let Some(o) = src.get("options").and_then(Value::as_object) {
        for (from, to) in [
            ("temperature", "temperature"),
            ("top_p", "top_p"),
            ("seed", "seed"),
            ("stop", "stop"),
            ("num_predict", "max_tokens"),
        ] {
            if let Some(v) = o.get(from) {
                out.insert(to.into(), v.clone());
            }
        }
    }
    match src.get("format") {
        Some(Value::String(s)) if s == "json" => {
            out.insert("response_format".into(), json!({"type": "json_object"}));
        }
        Some(schema @ Value::Object(_)) => {
            out.insert(
                "response_format".into(),
                json!({"type": "json_schema", "json_schema": {"name": "schema", "schema": schema}}),
            );
        }
        _ => {}
    }
    if let Some(t) = src.get("tools") {
        out.insert("tools".into(), t.clone());
    }
}

pub fn chat_to_openai(body: &Value) -> Result<Value, String> {
    let model = body.get("model").and_then(Value::as_str).ok_or("`model` is required")?;
    let messages: Vec<Value> = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("`messages` is required")?
        .iter()
        .map(convert_message)
        .collect();
    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("messages".into(), Value::Array(messages));
    out.insert("stream".into(), json!(wants_stream(body)));
    apply_options(body, &mut out);
    Ok(Value::Object(out))
}

pub fn generate_to_openai(body: &Value) -> Result<Value, String> {
    let model = body.get("model").and_then(Value::as_str).ok_or("`model` is required")?;
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let images = body
        .get("images")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut messages = Vec::new();
    if let Some(sys) = body.get("system").and_then(Value::as_str) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    messages.push(convert_message(
        &json!({"role": "user", "content": prompt, "images": images}),
    ));
    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("messages".into(), Value::Array(messages));
    out.insert("stream".into(), json!(wants_stream(body)));
    apply_options(body, &mut out);
    Ok(Value::Object(out))
}

pub fn embed_to_openai(body: &Value) -> Result<Value, String> {
    let model = body.get("model").and_then(Value::as_str).ok_or("`model` is required")?;
    let input = body
        .get("input")
        .or_else(|| body.get("prompt"))
        .cloned()
        .ok_or("`input` is required")?;
    Ok(json!({"model": model, "input": input}))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flavor {
    Chat,
    Generate,
}

fn text_frame(flavor: Flavor, model: &str, text: &str, done: bool) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("model".into(), json!(model));
    m.insert("created_at".into(), json!(now_rfc3339()));
    match flavor {
        Flavor::Chat => m.insert("message".into(), json!({"role": "assistant", "content": text})),
        Flavor::Generate => m.insert("response".into(), json!(text)),
    };
    m.insert("done".into(), json!(done));
    m
}

fn done_reason(finish: Option<&str>) -> &str {
    match finish {
        Some("length") => "length",
        _ => "stop",
    }
}

/// OpenAI 비스트리밍 응답 → Ollama 응답.
pub fn chat_response_to_ollama(flavor: Flavor, model: &str, resp: &Value) -> Value {
    let choice = &resp["choices"][0];
    let text = choice["message"]["content"].as_str().unwrap_or("");
    let mut m = text_frame(flavor, model, text, true);
    if let Some(tc) = choice["message"].get("tool_calls").filter(|_| flavor == Flavor::Chat) {
        m["message"]["tool_calls"] = tc.clone();
    }
    m.insert(
        "done_reason".into(),
        json!(done_reason(choice["finish_reason"].as_str())),
    );
    m.insert("prompt_eval_count".into(), resp["usage"]["prompt_tokens"].clone());
    m.insert("eval_count".into(), resp["usage"]["completion_tokens"].clone());
    Value::Object(m)
}

pub fn embed_response_to_ollama(model: &str, resp: &Value) -> Value {
    let embeddings: Vec<Value> = resp["data"]
        .as_array()
        .map(|d| d.iter().map(|e| e["embedding"].clone()).collect())
        .unwrap_or_default();
    json!({"model": model, "embeddings": embeddings, "prompt_eval_count": resp["usage"]["prompt_tokens"]})
}

/// 업스트림 OpenAI SSE 바이트를 Ollama NDJSON 라인으로 변환한다. 청크 경계를 넘는 라인을 버퍼링한다.
pub struct SseToNdjson {
    flavor: Flavor,
    model: String,
    buf: Vec<u8>,
    finish: Option<String>,
    usage: Option<Value>,
    done_sent: bool,
}

impl SseToNdjson {
    pub fn new(flavor: Flavor, model: &str) -> Self {
        Self {
            flavor,
            model: model.to_string(),
            buf: Vec::new(),
            finish: None,
            usage: None,
            done_sent: false,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Bytes> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            self.on_line(String::from_utf8_lossy(&line).trim(), &mut out);
        }
        out
    }

    /// 업스트림이 `[DONE]` 없이 끝난 경우 종료 프레임을 보장한다.
    pub fn finish(&mut self) -> Vec<Bytes> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.on_line(String::from_utf8_lossy(&rest).trim(), &mut out);
        }
        self.emit_done(&mut out);
        out
    }

    fn on_line(&mut self, line: &str, out: &mut Vec<Bytes>) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return;
        };
        if data == "[DONE]" {
            self.emit_done(out);
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return;
        };
        if let Some(e) = v.get("error") {
            let msg = e["message"].as_str().or_else(|| e.as_str()).unwrap_or("upstream error");
            out.push(ndjson(&json!({"error": msg})));
            self.done_sent = true;
            return;
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            self.usage = Some(u.clone());
        }
        let choice = &v["choices"][0];
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish = Some(f.to_string());
        }
        if let Some(text) = choice["delta"]["content"].as_str().filter(|t| !t.is_empty()) {
            out.push(ndjson(&Value::Object(text_frame(
                self.flavor,
                &self.model,
                text,
                false,
            ))));
        }
    }

    fn emit_done(&mut self, out: &mut Vec<Bytes>) {
        if self.done_sent {
            return;
        }
        self.done_sent = true;
        let mut m = text_frame(self.flavor, &self.model, "", true);
        m.insert("done_reason".into(), json!(done_reason(self.finish.as_deref())));
        if let Some(u) = &self.usage {
            m.insert("prompt_eval_count".into(), u["prompt_tokens"].clone());
            m.insert("eval_count".into(), u["completion_tokens"].clone());
        }
        out.push(ndjson(&Value::Object(m)));
    }
}

fn ndjson(v: &Value) -> Bytes {
    let mut s = v.to_string();
    s.push('\n');
    Bytes::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_B64: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    #[test]
    fn chat_text_converts_with_default_stream_and_options() {
        let b = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
                       "options":{"temperature":0.2,"num_predict":64,"stop":["x"]},"format":"json"});
        let o = chat_to_openai(&b).unwrap();
        assert_eq!(o["stream"], json!(true));
        assert_eq!(o["messages"][0]["content"], "hi");
        assert_eq!(o["temperature"], json!(0.2));
        assert_eq!(o["max_tokens"], json!(64));
        assert_eq!(o["response_format"]["type"], "json_object");
    }

    #[test]
    fn chat_images_become_data_uri_parts() {
        let b = json!({"model":"m","stream":false,"messages":[{"role":"user","content":"what?","images":[PNG_B64]}]});
        let o = chat_to_openai(&b).unwrap();
        let c = &o["messages"][0]["content"];
        assert_eq!(c[0], json!({"type":"text","text":"what?"}));
        assert_eq!(c[1]["type"], "image_url");
        assert!(
            c[1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,iVBOR")
        );
        assert_eq!(o["stream"], json!(false));
    }

    #[test]
    fn jpeg_is_sniffed() {
        assert!(image_data_uri("/9j/4AAQSkZJRgABAQ==").starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn generate_builds_system_and_user_messages() {
        let o = generate_to_openai(&json!({"model":"m","prompt":"p","system":"s","images":[PNG_B64]})).unwrap();
        assert_eq!(o["messages"][0], json!({"role":"system","content":"s"}));
        assert_eq!(o["messages"][1]["content"][1]["type"], "image_url");
    }

    #[test]
    fn embed_accepts_string_and_array() {
        assert_eq!(
            embed_to_openai(&json!({"model":"m","input":["a","b"]})).unwrap()["input"],
            json!(["a", "b"])
        );
        assert!(embed_to_openai(&json!({"model":"m"})).is_err());
    }

    #[test]
    fn non_stream_response_maps_usage_counts() {
        let r = json!({"choices":[{"message":{"content":"yo"},"finish_reason":"length"}],
                       "usage":{"prompt_tokens":3,"completion_tokens":2}});
        let o = chat_response_to_ollama(Flavor::Chat, "m", &r);
        assert_eq!(o["message"]["content"], "yo");
        assert_eq!(o["done"], json!(true));
        assert_eq!(o["done_reason"], "length");
        assert_eq!(o["prompt_eval_count"], 3);
        let g = chat_response_to_ollama(Flavor::Generate, "m", &r);
        assert_eq!(g["response"], "yo");
    }

    #[test]
    fn sse_to_ndjson_handles_split_chunks_and_final_frame() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"한\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"글\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n\
                   data: [DONE]\n\n";
        let mut conv = SseToNdjson::new(Flavor::Chat, "m");
        let mut lines = Vec::new();
        // 3바이트 단위로 쪼개 임의 경계(UTF-8 중간 포함)를 흉내낸다.
        for c in sse.as_bytes().chunks(3) {
            lines.extend(conv.feed(c));
        }
        lines.extend(conv.finish());
        let frames: Vec<Value> = lines.iter().map(|l| serde_json::from_slice(l).unwrap()).collect();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["message"]["content"], "한");
        assert_eq!(frames[1]["message"]["content"], "글");
        assert_eq!(frames[2]["done"], json!(true));
        assert_eq!(frames[2]["eval_count"], 2);
        assert_eq!(frames[2]["done_reason"], "stop");
    }

    #[test]
    fn finish_emits_done_when_upstream_omits_done_marker() {
        let mut conv = SseToNdjson::new(Flavor::Generate, "m");
        assert!(
            conv.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n")
                .len()
                == 1
        );
        let last = conv.finish();
        assert_eq!(last.len(), 1);
        assert!(conv.finish().is_empty(), "종료 프레임은 한 번만");
    }

    #[test]
    fn error_frame_becomes_ndjson_error_and_ends_the_stream() {
        let mut conv = SseToNdjson::new(Flavor::Chat, "m");
        let out = conv.feed(
            b"event: error\ndata: {\"error\":{\"message\":\"blocked\",\"code\":\"output_policy_violation\"}}\n\n",
        );
        assert_eq!(out.len(), 1);
        let v: Value = serde_json::from_slice(&out[0]).unwrap();
        assert_eq!(v["error"], "blocked");
        assert!(conv.finish().is_empty(), "오류 뒤에는 done 프레임을 보내지 않는다");
    }
}
