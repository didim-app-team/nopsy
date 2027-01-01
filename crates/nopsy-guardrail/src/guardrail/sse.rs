//! OpenAI SSE 스트림 출력 가드. `delta.content`(및 reasoning/text) 텍스트만 필터링하고 나머지 프레임은 그대로 통과시킨다.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use nopsy_common::{GuardrailAction, OutputGuard, TextFilter};
use serde_json::{Value, json};

/// 필터링 대상 필드(choice 기준 경로). `delta.*`는 채팅, `text`는 레거시 완성.
const FIELDS: [&str; 4] = ["content", "reasoning_content", "reasoning", "text"];

pub const ERROR_CODE: &str = "output_policy_violation";

pub fn error_frame() -> Bytes {
    let body = json!({"error": {
        "message": "response blocked by guardrail",
        "type": "invalid_request_error",
        "code": ERROR_CODE,
    }});
    Bytes::from(format!("event: error\ndata: {body}\n\n"))
}

pub struct SseGuard {
    guard: Arc<dyn OutputGuard>,
    buf: Vec<u8>,
    filters: BTreeMap<(u64, &'static str), Box<dyn TextFilter>>,
    /// 마지막으로 본 프레임 모양(종료 시 보류 텍스트 방출용 합성 프레임의 id/model).
    template: Option<Value>,
    pub action: GuardrailAction,
    stopped: bool,
}

fn slot<'a>(choice: &'a mut Value, field: &str) -> &'a mut Value {
    if field == "text" {
        &mut choice["text"]
    } else {
        &mut choice["delta"][field]
    }
}

impl SseGuard {
    pub fn new(guard: Arc<dyn OutputGuard>) -> Self {
        Self {
            guard,
            buf: Vec::new(),
            filters: BTreeMap::new(),
            template: None,
            action: GuardrailAction::Allow,
            stopped: false,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Bytes> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        self.buf.extend_from_slice(chunk);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            self.on_line(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']), &mut out);
            if self.stopped {
                break;
            }
        }
        out
    }

    /// 업스트림이 끝났다: 남은 줄과 보류 텍스트를 모두 내보낸다.
    pub fn finish(&mut self) -> Vec<Bytes> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.on_line(String::from_utf8_lossy(&rest).trim_end_matches(['\r', '\n']), &mut out);
        }
        if !self.stopped {
            self.flush_all(&mut out);
        }
        out
    }

    fn on_line(&mut self, line: &str, out: &mut Vec<Bytes>) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            out.push(Bytes::from(format!("{line}\n")));
            return;
        };
        if data == "[DONE]" {
            self.flush_all(out);
            if !self.stopped {
                out.push(Bytes::from("data: [DONE]\n"));
            }
            return;
        }
        let Ok(mut v) = serde_json::from_str::<Value>(data) else {
            out.push(Bytes::from(format!("{line}\n")));
            return;
        };
        if !v["choices"].is_array() {
            out.push(Bytes::from(format!("{line}\n")));
            return;
        }
        self.template =
            Some(json!({"id": v["id"], "object": v["object"], "created": v["created"], "model": v["model"]}));
        let mut blocked = false;
        let mut changed = false;
        for choice in v["choices"].as_array_mut().into_iter().flatten() {
            let idx = choice["index"].as_u64().unwrap_or(0);
            let finished = choice["finish_reason"].as_str().is_some();
            for field in FIELDS {
                let Some(text) = slot(choice, field).as_str().map(str::to_string) else {
                    continue;
                };
                let f = self
                    .filters
                    .entry((idx, field))
                    .or_insert_with(|| self.guard.text_filter());
                let mut o = f.feed(&text);
                blocked |= o.blocked;
                self.action = merge_chunk(self.action, &o);
                let original = text.clone();
                let mut text = std::mem::take(&mut o.text);
                if finished && !blocked {
                    let tail = f.finish();
                    self.action = merge_chunk(self.action, &tail);
                    text.push_str(&tail.text);
                }
                changed |= text != original;
                *slot(choice, field) = Value::String(text);
            }
            if finished && !blocked {
                // 이 프레임에 없던 필드의 보류 텍스트도 finish 전에 내보낸다.
                for ((i, field), f) in self.filters.iter_mut() {
                    if *i != idx {
                        continue;
                    }
                    let tail = f.finish();
                    self.action = merge_chunk(self.action, &tail);
                    if !tail.text.is_empty() {
                        changed = true;
                        let s = slot(choice, field);
                        let cur = s.as_str().unwrap_or_default().to_string();
                        *s = Value::String(cur + &tail.text);
                    }
                }
            }
        }
        if changed || blocked {
            out.push(Bytes::from(format!("data: {v}\n")));
        } else {
            out.push(Bytes::from(format!("{line}\n")));
        }
        if blocked {
            self.stop(out);
        }
    }

    fn flush_all(&mut self, out: &mut Vec<Bytes>) {
        let mut pending: BTreeMap<(u64, &'static str), String> = BTreeMap::new();
        let mut blocked = false;
        for (key, f) in self.filters.iter_mut() {
            let tail = f.finish();
            blocked |= tail.blocked;
            self.action = merge_chunk(self.action, &tail);
            if !tail.text.is_empty() {
                pending.insert(*key, tail.text);
            }
        }
        if !pending.is_empty() {
            let mut frame = self.template.clone().unwrap_or_else(|| json!({}));
            frame["choices"] = json!([]);
            for ((idx, field), text) in pending {
                let mut choice = json!({"index": idx});
                *slot(&mut choice, field) = Value::String(text);
                frame["choices"].as_array_mut().unwrap().push(choice);
            }
            out.push(Bytes::from(format!("data: {frame}\n\n")));
        }
        if blocked {
            self.stop(out);
        }
    }

    fn stop(&mut self, out: &mut Vec<Bytes>) {
        self.action = GuardrailAction::Blocked;
        self.stopped = true;
        self.filters.clear();
        out.push(Bytes::from("\n"));
        out.push(error_frame());
    }
}

fn merge_chunk(a: GuardrailAction, c: &nopsy_common::FilterChunk) -> GuardrailAction {
    if c.blocked {
        GuardrailAction::Blocked
    } else if c.redacted {
        a.merge(GuardrailAction::Redacted)
    } else {
        a
    }
}

/// 업스트림 SSE 바이트 스트림에 출력 가드를 적용한다. 종료 시 최종 판정을 `on_done`으로 알린다.
pub fn guard_stream<S, F, E>(stream: S, guard: Arc<dyn OutputGuard>, on_done: F) -> impl Stream<Item = Result<Bytes, E>>
where
    S: Stream<Item = Result<Bytes, E>>,
    F: FnOnce(GuardrailAction) + Send + 'static,
    E: Send + 'static,
{
    let g = Arc::new(Mutex::new(SseGuard::new(guard)));
    let tail = g.clone();
    let on_done = Arc::new(Mutex::new(Some(on_done)));
    stream
        .map_ok(move |b| g.lock().unwrap().feed(&b))
        .chain(futures::stream::once(async move {
            let mut g = tail.lock().unwrap();
            let lines = g.finish();
            if let Some(f) = on_done.lock().unwrap().take() {
                f(g.action);
            }
            Ok(lines)
        }))
        .map_ok(|lines| futures::stream::iter(lines.into_iter().map(Ok::<_, E>)))
        .try_flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardrail::Guardrail;
    use nopsy_common::{CanonicalRequest, GuardrailEngine, Protocol, Task};

    async fn guard_with_email_token() -> (Arc<dyn OutputGuard>, String) {
        let g = Guardrail::new();
        let mut r = CanonicalRequest {
            request_id: "r".into(),
            protocol: Protocol::OpenAiChat,
            task: Task::Chat,
            model: "m".into(),
            stream: true,
            body: json!({"messages":[{"role":"user","content":"a@b.com"}]}),
            input_modalities: Default::default(),
            audio_bytes: None,
            tenant_id: "t".into(),
            route_hint: None,
            vault_roundtrip: true,
        };
        let v = g.check_input(&mut r).await;
        let tok = r.body["messages"][0]["content"].as_str().unwrap().to_string();
        (v.output.unwrap(), tok)
    }

    fn frame(content: &str, finish: Option<&str>) -> String {
        let v = json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{"content":content},"finish_reason":finish}]});
        format!("data: {v}\n\n")
    }

    fn content_of(lines: &[Bytes]) -> String {
        let all: String = lines.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
        all.lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .filter_map(|v| {
                Some(
                    v["choices"]
                        .as_array()?
                        .iter()
                        .filter_map(|c| c["delta"]["content"].as_str())
                        .collect::<String>(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn restores_token_split_across_frames_and_bytes() {
        let (guard, tok) = guard_with_email_token().await;
        let (a, b) = tok.split_at(10);
        let wire = format!(
            "{}{}{}{}data: [DONE]\n\n",
            frame("메일: ", None),
            frame(a, None),
            frame(&format!("{b} 입니다."), None),
            frame("", Some("stop")),
        );
        let mut g = SseGuard::new(guard);
        let mut out = Vec::new();
        for chunk in wire.as_bytes().chunks(7) {
            out.extend(g.feed(chunk));
        }
        out.extend(g.finish());
        assert_eq!(content_of(&out), "메일: a@b.com 입니다.");
        let text: String = out.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
        assert!(text.contains("data: [DONE]"));
        assert!(!text.contains("[[PII"), "토큰이 클라이언트에 노출되면 안 된다");
        assert_eq!(g.action, GuardrailAction::Allow);
    }

    #[tokio::test]
    async fn held_text_is_flushed_on_finish_reason_frame() {
        let (guard, _) = guard_with_email_token().await;
        let wire = format!(
            "{}{}data: [DONE]\n\n",
            frame("연락처 010-12", None),
            frame("", Some("stop"))
        );
        let mut g = SseGuard::new(guard);
        let mut out = g.feed(wire.as_bytes());
        out.extend(g.finish());
        assert_eq!(content_of(&out), "연락처 010-12");
    }

    #[tokio::test]
    async fn pii_in_output_is_masked_and_action_is_redacted() {
        let (guard, _) = guard_with_email_token().await;
        let wire = format!("{}{}", frame("번호 010-1234-5", None), frame("678 끝", Some("stop")));
        let mut g = SseGuard::new(guard);
        let mut out = g.feed(wire.as_bytes());
        out.extend(g.finish());
        assert_eq!(content_of(&out), "번호 [REDACTED:KR_PHONE] 끝");
        assert_eq!(g.action, GuardrailAction::Redacted);
    }

    #[tokio::test]
    async fn secret_in_output_emits_error_frame_and_stops() {
        let (guard, _) = guard_with_email_token().await;
        let wire = format!(
            "{}{}{}data: [DONE]\n\n",
            frame("키: sk-abcdefghijklmnop", None),
            frame("qrstuvwxyz0123 ", None),
            frame("이후 텍스트", None),
        );
        let mut g = SseGuard::new(guard);
        let mut out = g.feed(wire.as_bytes());
        out.extend(g.finish());
        let text: String = out.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
        assert!(!text.contains("sk-abc"), "시크릿 접두사도 나가면 안 된다: {text}");
        assert!(text.contains("event: error") && text.contains(ERROR_CODE));
        assert!(!text.contains("이후 텍스트") && !text.contains("[DONE]"));
        assert_eq!(g.action, GuardrailAction::Blocked);
    }

    #[tokio::test]
    async fn non_content_frames_and_comments_pass_through() {
        let (guard, _) = guard_with_email_token().await;
        let usage = "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n";
        let wire = format!(": keep-alive\n\n{usage}");
        let mut g = SseGuard::new(guard);
        let out = g.feed(wire.as_bytes());
        let text: String = out.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
        assert_eq!(text, wire);
    }

    #[tokio::test]
    async fn guard_stream_reports_final_action() {
        let (guard, _) = guard_with_email_token().await;
        let seen = Arc::new(Mutex::new(None));
        let s2 = seen.clone();
        let wire = frame("x 010-1234-5678 ", Some("stop"));
        let up = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(wire))]);
        let out: Vec<Bytes> = guard_stream(up, guard, move |a| *s2.lock().unwrap() = Some(a))
            .try_collect()
            .await
            .unwrap();
        assert_eq!(content_of(&out), "x [REDACTED:KR_PHONE] ");
        assert_eq!(*seen.lock().unwrap(), Some(GuardrailAction::Redacted));
    }
}
