use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use nopsy_common::{GuardrailAction, OutputGuard, Usage};
use serde_json::Value;

use crate::audit::SharedAction;
use crate::cache::record::CacheWrite;
use crate::error::ApiError;
use crate::guardrail::{self, sse};
use crate::metrics::Metrics;
use crate::quota::Settlement;

/// 응답에 부착할 `x-nopsy-*` 메타데이터 (ARCHITECTURE.md §3.1).
pub struct Meta {
    pub request_id: String,
    pub resolved_model: String,
    pub pool: String,
    pub guardrail: GuardrailAction,
    pub cache_status: &'static str,
}

/// 출력 가드레일 적용에 필요한 요청 단위 컨텍스트.
#[derive(Clone)]
pub struct OutputCtx {
    pub guard: Arc<dyn OutputGuard>,
    pub metrics: Arc<Metrics>,
    pub action: SharedAction,
}

pub fn blocked_error() -> ApiError {
    ApiError::bad_request(sse::ERROR_CODE, "response blocked by guardrail")
}

pub fn upstream_error(e: reqwest::Error) -> ApiError {
    ApiError::upstream(format!("upstream request failed: {e}"))
}

pub fn apply_meta(h: &mut HeaderMap, meta: &Meta) {
    let mut put = |k: &'static str, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            h.insert(HeaderName::from_static(k), v);
        }
    };
    put("x-nopsy-request-id", &meta.request_id);
    put("x-nopsy-cache-status", meta.cache_status);
    put("x-nopsy-guardrail-action", meta.guardrail.as_str());
    put("x-nopsy-backend-pool", &meta.pool);
    put("x-nopsy-resolved-model", &meta.resolved_model);
}

fn usage_of(v: &Value) -> Option<Usage> {
    let u = v.get("usage").filter(|u| u.is_object())?;
    let prompt = u["prompt_tokens"].as_u64().or_else(|| u["total_tokens"].as_u64())?;
    Some(Usage {
        prompt_tokens: prompt,
        completion_tokens: u["completion_tokens"].as_u64().unwrap_or(0),
    })
}

/// 비스트리밍 응답 본문의 `usage`. 없으면(STT 등) 선차감 추정치로 대체한다.
pub fn usage_from_body(body: &[u8], estimated_prompt: u64) -> Usage {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| usage_of(&v))
        .unwrap_or(Usage {
            prompt_tokens: estimated_prompt,
            completion_tokens: 0,
        })
}

/// SSE 바이트 스트림에서 마지막 `usage`를 수집한다 (청크 경계를 넘는 라인 버퍼링).
#[derive(Default)]
pub struct UsageSniffer {
    buf: Vec<u8>,
    pub usage: Option<Usage>,
}

impl UsageSniffer {
    pub fn feed(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                continue;
            }
            if let Some(u) = serde_json::from_str::<Value>(data).ok().and_then(|v| usage_of(&v)) {
                self.usage = Some(u);
            }
        }
    }
}

struct Tap {
    sniffer: UsageSniffer,
    st: Option<Settlement>,
    estimated: u64,
}

/// 업스트림 SSE를 그대로 통과시키며 `usage`를 수집한다. 스트림이 끝까지 소비되면 정산 값을 확정하고,
/// 중간에 drop되면(클라이언트 끊김) `Settlement::drop`이 리스만 반납한다.
pub fn tap<S>(stream: S, st: Settlement, estimated: u64) -> impl Stream<Item = reqwest::Result<Bytes>>
where
    S: Stream<Item = reqwest::Result<Bytes>>,
{
    let tap = Arc::new(Mutex::new(Tap {
        sniffer: UsageSniffer::default(),
        st: Some(st),
        estimated,
    }));
    let end = tap.clone();
    let tail = futures::stream::once(async move {
        let mut t = end.lock().unwrap();
        let usage = t.sniffer.usage.unwrap_or(Usage {
            prompt_tokens: t.estimated,
            completion_tokens: 0,
        });
        if let Some(st) = t.st.as_mut() {
            st.usage = Some(usage);
        }
    })
    .filter_map(|()| async { None::<reqwest::Result<Bytes>> });
    stream
        .inspect_ok(move |b| {
            let mut t = tap.lock().unwrap();
            t.sniffer.feed(b);
            if let Some(o) = t.st.as_mut().and_then(|st| st.obs.as_mut()) {
                o.first_chunk();
            }
        })
        .chain(tail)
}

fn is_sse(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
}

fn head(status: u16, content_type: Option<HeaderValue>, meta: &Meta) -> axum::http::response::Parts {
    let mut out = Response::new(());
    *out.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    if let Some(ct) = content_type {
        out.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    apply_meta(out.headers_mut(), meta);
    out.into_parts().0
}

/// 업스트림 응답을 중계하고 정산을 확정한다.
/// - 업스트림 오류(비 2xx): 토큰 0으로 정산(선차감 환불).
/// - SSE: 스트리밍하며 `usage`를 수집, 종료 시 정산. 출력 가드가 있으면 Hold-back 필터를 거친다(헤더는 입력 판정만 반영).
/// - 그 외: 본문을 읽어 `usage`로 정산, 출력 가드를 적용한 뒤 헤더(`x-nopsy-guardrail-action`)에 입력·출력 판정을 합쳐 반환.
pub async fn relay_settled(
    resp: reqwest::Response,
    mut meta: Meta,
    mut st: Settlement,
    estimated: u64,
    out: Option<OutputCtx>,
    cache: Option<CacheWrite>,
) -> Result<Response, ApiError> {
    let status = resp.status();
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok());
    st.observe(status.as_u16(), meta.cache_status);
    if !status.is_success() {
        let bytes = resp.bytes().await.map_err(upstream_error)?;
        st.usage = Some(Usage::default());
        st.finish().await;
        return Ok(Response::from_parts(
            head(status.as_u16(), ct, &meta),
            Body::from(bytes),
        ));
    }
    if is_sse(&resp) {
        let parts = head(status.as_u16(), ct, &meta);
        let action = SharedAction::default();
        let upstream = match out {
            Some(o) => {
                let a = action.clone();
                sse::guard_stream(resp.bytes_stream(), o.guard, move |x| {
                    o.metrics.guardrail_action("output", x.as_str());
                    o.action.merge(x);
                    a.merge(x);
                })
                .boxed()
            }
            None => resp.bytes_stream().boxed(),
        };
        let body = match cache {
            Some(c) => Body::from_stream(tap(c.record_stream(upstream, action), st, estimated)),
            None => Body::from_stream(tap(upstream, st, estimated)),
        };
        return Ok(Response::from_parts(parts, body));
    }
    let mut bytes = resp.bytes().await.map_err(upstream_error)?;
    st.usage = Some(usage_from_body(&bytes, estimated));
    let mut output = GuardrailAction::Allow;
    if let Some(o) = out
        && let Ok(mut v) = serde_json::from_slice::<Value>(&bytes)
    {
        let action = guardrail::guard_json(o.guard.as_ref(), &mut v);
        o.metrics.guardrail_action("output", action.as_str());
        o.action.merge(action);
        meta.guardrail = meta.guardrail.merge(action);
        output = action;
        if action == GuardrailAction::Blocked {
            st.finish().await;
            let mut r = axum::response::IntoResponse::into_response(blocked_error());
            apply_meta(r.headers_mut(), &meta);
            return Ok(r);
        }
        // 복원(Allow)도 본문을 바꾸므로 가드가 있으면 항상 다시 직렬화한다.
        bytes = Bytes::from(serde_json::to_vec(&v).unwrap_or_default());
    }
    if let Some(c) = cache {
        c.store_json(&bytes, output);
    }
    st.finish().await;
    Ok(Response::from_parts(
        head(status.as_u16(), ct, &meta),
        Body::from(bytes),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_from_body_prefers_response_then_estimate() {
        let b = br#"{"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
        assert_eq!(
            usage_from_body(b, 99),
            Usage {
                prompt_tokens: 3,
                completion_tokens: 2
            }
        );
        let rerank = br#"{"usage":{"total_tokens":7}}"#;
        assert_eq!(
            usage_from_body(rerank, 99),
            Usage {
                prompt_tokens: 7,
                completion_tokens: 0
            }
        );
        assert_eq!(
            usage_from_body(br#"{"text":"x"}"#, 99),
            Usage {
                prompt_tokens: 99,
                completion_tokens: 0
            }
        );
    }

    #[test]
    fn sniffer_finds_usage_across_chunk_boundaries() {
        let mut s = UsageSniffer::default();
        let line = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n";
        for c in line.as_bytes().chunks(5) {
            s.feed(c);
        }
        assert_eq!(
            s.usage,
            Some(Usage {
                prompt_tokens: 3,
                completion_tokens: 2
            })
        );
    }
}
