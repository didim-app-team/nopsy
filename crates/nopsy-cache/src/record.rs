//! 응답 적재(정상 완결·크기·출력 가드 확인)와 SSE 리플레이.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use nopsy_common::{GuardrailAction, Task};
use serde_json::Value;

use super::semantic::SemanticCache;
use super::store::{Entry, Kind, TieredCache};
use super::{CacheProfile, SharedAction};

/// 적재 대상 요청의 컨텍스트. 응답이 조건을 만족할 때만 저장한다.
#[derive(Clone)]
pub struct CacheWrite {
    pub cache: Arc<TieredCache>,
    pub key: String,
    pub task: Task,
    /// L3 적재 정보(조회 때 계산한 임베딩 재사용).
    pub semantic: Option<SemanticWrite>,
}

#[derive(Clone)]
pub struct SemanticWrite {
    pub cache: Arc<SemanticCache>,
    pub ns: String,
    pub model_alias: String,
    pub embedding: Vec<f32>,
}

/// 비스트리밍 본문이 적재 조건을 만족하는가.
/// 프로파일 `nopsy`: `chat`은 모든 choice가 `finish_reason == "stop"`.
/// 프로파일 `aura`: `chat`은 `length`만 제외(`tool_calls` 저장).
/// `embedding`은 `data` 존재.
pub fn json_storable(task: Task, body: &[u8]) -> bool {
    json_storable_for(CacheProfile::Nopsy, task, body)
}

pub fn json_storable_for(profile: CacheProfile, task: Task, body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    match task {
        Task::Chat => v["choices"].as_array().is_some_and(|c| {
            !c.is_empty()
                && c.iter().all(|choice| match profile {
                    CacheProfile::Nopsy => choice["finish_reason"] == "stop",
                    CacheProfile::Aura => choice["finish_reason"] != "length",
                })
        }),
        Task::Embedding => v["data"].as_array().is_some_and(|d| !d.is_empty()),
        _ => false,
    }
}

/// SSE 전체가 정상 완결(`[DONE]`, 오류 이벤트 없음, 모든 choice가 `stop`으로 종료)인가.
pub fn sse_storable(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    let mut done = false;
    let mut finish: BTreeMap<u64, bool> = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with("event: error") {
            return false;
        }
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return false;
        };
        if v.get("error").is_some() {
            return false;
        }
        for c in v["choices"].as_array().into_iter().flatten() {
            let idx = c["index"].as_u64().unwrap_or(0);
            let fr = &c["finish_reason"];
            if !fr.is_null() {
                finish.insert(idx, fr == "stop");
            } else {
                finish.entry(idx).or_insert(false);
            }
        }
    }
    done && !finish.is_empty() && finish.values().all(|ok| *ok)
}

impl CacheWrite {
    fn max(&self) -> usize {
        self.cache.settings.max_cacheable_response_bytes
    }

    fn put(&self, entry: Entry) {
        self.cache.store(self.key.clone(), &entry);
        if let Some(s) = &self.semantic {
            s.cache
                .spawn_store(s.ns.clone(), s.model_alias.clone(), s.embedding.clone(), &entry);
        }
    }

    /// 비스트리밍 응답을 조건 충족 시 적재한다.
    pub fn store_json(&self, body: &Bytes, output: GuardrailAction) {
        if output == GuardrailAction::Allow
            && body.len() <= self.max()
            && json_storable_for(self.cache.settings.profile, self.task, body)
        {
            self.put(Entry {
                kind: Kind::Json,
                body: body.clone(),
            });
        }
    }

    /// SSE 스트림을 통과시키며 기록하고, 정상 종료 시 조건 충족이면 적재한다. 클라이언트가 중간에 끊으면 적재하지 않는다.
    pub fn record_stream<S, E>(self, stream: S, output: SharedAction) -> impl Stream<Item = Result<Bytes, E>>
    where
        S: Stream<Item = Result<Bytes, E>>,
    {
        #[derive(Default)]
        struct Rec {
            buf: Vec<u8>,
            over: bool,
            failed: bool,
        }
        let rec = Arc::new(Mutex::new(Rec::default()));
        let (r1, r2) = (rec.clone(), rec);
        let max = self.max();
        let tail = futures::stream::once(async move {
            let r = r2.lock().unwrap();
            if !r.over && !r.failed && output.get() == GuardrailAction::Allow && sse_storable(&r.buf) {
                self.put(Entry {
                    kind: Kind::Sse,
                    body: Bytes::from(r.buf.clone()),
                });
            }
        })
        .filter_map(|()| async { None::<Result<Bytes, E>> });
        stream
            .inspect(move |item| {
                let mut r = r1.lock().unwrap();
                match item {
                    Ok(b) if !r.over => {
                        if r.buf.len() + b.len() > max {
                            r.over = true;
                            r.buf.clear();
                        } else {
                            r.buf.extend_from_slice(b);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => r.failed = true,
                }
            })
            .chain(tail)
    }
}

/// 저장된 SSE를 이벤트(`\n\n`) 단위 청크로 나눈다.
pub fn replay_chunks(body: &Bytes) -> Vec<Bytes> {
    let mut out = Vec::new();
    let mut start = 0;
    let b = body.as_ref();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\n' && b[i + 1] == b'\n' {
            out.push(body.slice(start..i + 2));
            start = i + 2;
            i += 2;
        } else {
            i += 1;
        }
    }
    if start < b.len() {
        out.push(body.slice(start..));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_storable_rules() {
        let ok = br#"{"choices":[{"finish_reason":"stop"},{"finish_reason":"stop"}]}"#;
        assert!(json_storable(Task::Chat, ok));
        assert!(!json_storable(
            Task::Chat,
            br#"{"choices":[{"finish_reason":"length"}]}"#
        ));
        assert!(!json_storable(
            Task::Chat,
            br#"{"choices":[{"finish_reason":"stop"},{"finish_reason":"tool_calls"}]}"#
        ));
        assert!(json_storable_for(
            CacheProfile::Aura,
            Task::Chat,
            br#"{"choices":[{"finish_reason":"tool_calls"}]}"#
        ));
        assert!(!json_storable_for(
            CacheProfile::Aura,
            Task::Chat,
            br#"{"choices":[{"finish_reason":"length"}]}"#
        ));
        assert!(!json_storable(Task::Chat, br#"{"choices":[]}"#));
        assert!(!json_storable(Task::Chat, b"not json"));
        assert!(json_storable(Task::Embedding, br#"{"data":[{"embedding":[0.1]}]}"#));
        assert!(!json_storable(Task::Embedding, br#"{"data":[]}"#));
        assert!(!json_storable(Task::Rerank, br#"{"results":[]}"#));
    }

    #[test]
    fn sse_storable_rules() {
        let ok = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"},\"finish_reason\":null}]}\n\n\
                  data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                  data: {\"choices\":[],\"usage\":{}}\n\ndata: [DONE]\n\n";
        assert!(sse_storable(ok.as_bytes()));
        assert!(!sse_storable(ok.replace("\"stop\"", "\"length\"").as_bytes()));
        assert!(
            !sse_storable(ok.replace("data: [DONE]\n\n", "").as_bytes()),
            "[DONE] 필요"
        );
        assert!(!sse_storable(format!("event: error\n{ok}").as_bytes()));
        assert!(!sse_storable(b"data: [DONE]\n\n"), "choice 없음");
        // 두 choice 중 하나만 종료.
        let two = "data: {\"choices\":[{\"index\":0,\"finish_reason\":\"stop\"},{\"index\":1,\"finish_reason\":null}]}\n\ndata: [DONE]\n\n";
        assert!(!sse_storable(two.as_bytes()));
    }

    #[test]
    fn replay_splits_on_event_boundaries_and_roundtrips() {
        let body = Bytes::from_static(b"data: a\n\ndata: b\n\ndata: [DONE]\n\n");
        let chunks = replay_chunks(&body);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks.concat(), body.to_vec());
        assert_eq!(replay_chunks(&Bytes::from_static(b"tail")).concat(), b"tail");
    }
}
