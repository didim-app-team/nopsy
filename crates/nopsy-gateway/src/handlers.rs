use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use nopsy_common::{CanonicalRequest, GuardrailAction, Modality, Protocol, Task, Usage, VirtualKey, detect_modalities};
use serde_json::{Map, Value, json};

use crate::error::ApiError;
use crate::metrics::Obs;
use crate::ollama::{self, Flavor, SseToNdjson};
use crate::proxy::{self, Meta};
use crate::quota::Settlement;
use crate::state::AppState;

fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<Arc<VirtualKey>, ApiError> {
    match headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        Some(v) => {
            let token = v
                .strip_prefix("Bearer ")
                .ok_or_else(|| ApiError::unauthorized("expected bearer token"))?;
            state
                .keys
                .authenticate(token)
                .ok_or_else(|| ApiError::unauthorized("invalid api key"))
        }
        None => state
            .default_key_id
            .as_deref()
            .and_then(|id| state.keys.get(id))
            .ok_or_else(|| ApiError::unauthorized("missing bearer token")),
    }
}

/// 라우팅·가드레일을 통과해 업스트림 호출 준비가 끝난 요청.
struct Routed {
    req: CanonicalRequest,
    resolved_model: String,
    pool: String,
    url: String,
    guardrail: GuardrailAction,
    upstream_body: Value,
    estimated_tokens: u64,
}

impl Routed {
    fn meta(&self, cache_status: &'static str) -> Meta {
        Meta {
            request_id: self.req.request_id.clone(),
            resolved_model: self.resolved_model.clone(),
            pool: self.pool.clone(),
            guardrail: self.guardrail,
            cache_status,
        }
    }
}

fn note_tenant(obs: &mut Option<Obs>, key: &VirtualKey) {
    if let Some(o) = obs.as_mut() {
        o.tenant_id = key.tenant_id.clone();
    }
}

/// 승인 전 단계의 실패를 거절 요청으로 기록한다 (승인 후에는 `Settlement`가 기록한다).
fn rejected(obs: &mut Option<Obs>, e: ApiError) -> ApiError {
    if let Some(o) = obs.take() {
        o.reject(e.status.as_u16());
    }
    e
}

/// 쿼터 승인. 라우팅 검증을 통과한 요청에만 호출하므로 잘못된 요청은 쿼터를 소모하지 않는다.
/// 승인되면 관측 핸들(`Obs`)이 `Settlement`로 이동해 종료 시 요청·토큰·지연을 기록한다.
async fn admit(
    state: &AppState,
    key: &Arc<VirtualKey>,
    r: &Routed,
    obs: &mut Option<Obs>,
) -> Result<Settlement, ApiError> {
    let lease = match state.quota.acquire(key, &r.req.request_id, r.estimated_tokens).await {
        Ok(l) => l,
        Err(e) => {
            state.metrics.quota_rejection(&key.tenant_id, e.reason());
            return Err(e.into());
        }
    };
    let mut st = Settlement::new(state.quota.clone(), key.clone(), lease, r.resolved_model.clone());
    if let Some(mut o) = obs.take() {
        o.admitted();
        st.obs = Some(o);
    }
    Ok(st)
}

#[allow(clippy::too_many_arguments)]
/// OpenAI 형태 본문을 받아 인가 → 해석 → 가드레일 → 엔드포인트 선택까지 수행한다.
async fn prepare(
    state: &AppState,
    key: &VirtualKey,
    protocol: Protocol,
    task: Task,
    body: Value,
    audio_bytes: Option<u64>,
    path: &str,
    obs: &mut Option<Obs>,
) -> Result<Routed, ApiError> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("missing_model", "`model` is required"))?
        .to_string();
    if !key.allows_model(&model) {
        return Err(ApiError::forbidden(format!(
            "model `{model}` is not allowed for this key"
        )));
    }
    let stream = task == Task::Chat && body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let modalities = detect_modalities(&body);
    let mut req = new_request(protocol, task, model, stream, body, modalities);
    req.audio_bytes = audio_bytes;

    let resolution = state.models.resolve(&req, 0)?;
    let spec = resolution
        .candidates
        .into_iter()
        .next()
        .expect("resolution has a candidate");
    if let Some(o) = obs.as_mut() {
        o.model = spec.name.clone();
    }
    let guardrail = state.guardrail.check_input(&mut req).await;
    state.metrics.guardrail_action("input", guardrail.as_str());
    if guardrail == GuardrailAction::Blocked {
        return Err(ApiError::bad_request(
            "input_policy_violation",
            "request blocked by guardrail",
        ));
    }
    let ep = state
        .endpoints
        .pick(&spec.name, &req)
        .ok_or_else(|| ApiError::no_endpoint(&spec.name))?;

    let estimated_tokens = state.estimator.estimate_input_tokens(&req);
    let mut upstream_body = std::mem::take(&mut req.body);
    upstream_body["model"] = json!(spec.name);
    if stream {
        inject_include_usage(&mut upstream_body);
    }
    Ok(Routed {
        req,
        resolved_model: spec.name,
        pool: ep.pool,
        url: format!("{}{}", ep.base_url.trim_end_matches('/'), path),
        guardrail,
        upstream_body,
        estimated_tokens,
    })
}

pub async fn chat(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Result<Response, ApiError> {
    json_endpoint(s, h, body, Task::Chat, Protocol::OpenAiChat, "/v1/chat/completions").await
}

pub async fn embeddings(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Result<Response, ApiError> {
    json_endpoint(
        s,
        h,
        body,
        Task::Embedding,
        Protocol::OpenAiEmbeddings,
        "/v1/embeddings",
    )
    .await
}

pub async fn rerank(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Result<Response, ApiError> {
    json_endpoint(s, h, body, Task::Rerank, Protocol::OpenAiRerank, "/v1/rerank").await
}

fn parse_json(raw: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(raw).map_err(|e| ApiError::bad_request("invalid_json", e.to_string()))
}

async fn json_endpoint(
    state: AppState,
    headers: HeaderMap,
    raw: Bytes,
    task: Task,
    protocol: Protocol,
    path: &'static str,
) -> Result<Response, ApiError> {
    let mut obs = Some(Obs::new(&state.metrics, task.as_str(), protocol.as_str()));
    let res = async {
        let key = authenticate(&state, &headers)?;
        note_tenant(&mut obs, &key);
        let r = prepare(&state, &key, protocol, task, parse_json(&raw)?, None, path, &mut obs).await?;
        let st = admit(&state, &key, &r, &mut obs).await?;
        let resp = state
            .http
            .post(&r.url)
            .json(&r.upstream_body)
            .send()
            .await
            .map_err(proxy::upstream_error)?;
        let meta = r.meta("MISS");
        proxy::relay_settled(resp, meta, st, r.estimated_tokens).await
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

pub async fn audio_transcriptions(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut mp: Multipart,
) -> Result<Response, ApiError> {
    let mut obs = Some(Obs::new(
        &state.metrics,
        Task::AudioTranscription.as_str(),
        Protocol::OpenAiAudio.as_str(),
    ));
    let res = async {
        let key = authenticate(&state, &headers)?;
        note_tenant(&mut obs, &key);
        let mut parts: Vec<(String, Option<String>, Option<String>, Bytes)> = Vec::new();
        while let Some(f) = mp
            .next_field()
            .await
            .map_err(|e| ApiError::bad_request("invalid_multipart", e.to_string()))?
        {
            let name = f.name().unwrap_or_default().to_string();
            let filename = f.file_name().map(str::to_string);
            let ctype = f.content_type().map(str::to_string);
            let data = f
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request("invalid_multipart", e.to_string()))?;
            parts.push((name, filename, ctype, data));
        }
        let audio_bytes: u64 = parts.iter().filter(|p| p.1.is_some()).map(|p| p.3.len() as u64).sum();
        // 가드레일·라우팅에는 파일 바이트를 제외한 텍스트 필드만 전달한다.
        let text_fields: Map<String, Value> = parts
            .iter()
            .filter(|p| p.1.is_none())
            .map(|p| (p.0.clone(), json!(String::from_utf8_lossy(&p.3))))
            .collect();
        let r = prepare(
            &state,
            &key,
            Protocol::OpenAiAudio,
            Task::AudioTranscription,
            Value::Object(text_fields),
            Some(audio_bytes),
            "/v1/audio/transcriptions",
            &mut obs,
        )
        .await?;
        let st = admit(&state, &key, &r, &mut obs).await?;

        let mut form = reqwest::multipart::Form::new();
        for (name, filename, ctype, data) in parts {
            if name == "model" {
                form = form.text("model", r.resolved_model.clone());
            } else if let Some(filename) = filename {
                let mut part = reqwest::multipart::Part::bytes(data.to_vec()).file_name(filename);
                if let Some(ct) = ctype {
                    part = part
                        .mime_str(&ct)
                        .map_err(|e| ApiError::bad_request("invalid_multipart", e.to_string()))?;
                }
                form = form.part(name, part);
            } else {
                form = form.text(name, String::from_utf8_lossy(&data).into_owned());
            }
        }
        let resp = state
            .http
            .post(&r.url)
            .multipart(form)
            .send()
            .await
            .map_err(proxy::upstream_error)?;
        let meta = r.meta("BYPASS");
        proxy::relay_settled(resp, meta, st, r.estimated_tokens).await
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

pub async fn models(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let key = authenticate(&s, &headers)?;
    let data: Vec<Value> = s
        .models
        .catalog()
        .into_iter()
        .filter(|m| key.allows_model(&m.name))
        .map(|m| {
            json!({"id": m.name, "object": "model", "owned_by": "nopsy",
                   "x_nopsy_task": m.task.as_str(), "x_nopsy_modalities": m.modalities})
        })
        .collect();
    Ok(Json(json!({"object": "list", "data": data})).into_response())
}

// ---------- Ollama ----------

/// Ollama 클라이언트는 `{"error": "..."}` 형식을 기대한다.
pub struct OllamaError(pub ApiError);

impl From<ApiError> for OllamaError {
    fn from(e: ApiError) -> Self {
        Self(e)
    }
}

impl IntoResponse for OllamaError {
    fn into_response(self) -> Response {
        (self.0.status, Json(json!({"error": self.0.message}))).into_response()
    }
}

pub async fn ollama_chat(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Result<Response, OllamaError> {
    Ok(ollama_generation(s, h, body, Flavor::Chat).await?)
}

pub async fn ollama_generate(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Result<Response, OllamaError> {
    Ok(ollama_generation(s, h, body, Flavor::Generate).await?)
}

async fn ollama_generation(
    state: AppState,
    headers: HeaderMap,
    raw: Bytes,
    flavor: Flavor,
) -> Result<Response, ApiError> {
    let protocol = if flavor == Flavor::Chat {
        Protocol::OllamaChat
    } else {
        Protocol::OllamaGenerate
    };
    let mut obs = Some(Obs::new(&state.metrics, Task::Chat.as_str(), protocol.as_str()));
    let res = async {
        let key = authenticate(&state, &headers)?;
        note_tenant(&mut obs, &key);
        let src = parse_json(&raw)?;
        let converted = match flavor {
            Flavor::Chat => ollama::chat_to_openai(&src),
            Flavor::Generate => ollama::generate_to_openai(&src),
        }
        .map_err(|m| ApiError::bad_request("invalid_request", m))?;
        let stream = ollama::wants_stream(&src);
        let r = prepare(
            &state,
            &key,
            protocol,
            Task::Chat,
            converted,
            None,
            "/v1/chat/completions",
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &r, &mut obs).await?;
        let resp = state
            .http
            .post(&r.url)
            .json(&r.upstream_body)
            .send()
            .await
            .map_err(proxy::upstream_error)?;
        let requested = r.req.model.clone();
        let meta = r.meta("MISS");
        st.observe(resp.status().as_u16(), meta.cache_status);
        if !resp.status().is_success() {
            st.usage = Some(Usage::default());
            st.finish().await;
            return Ok(ollama_upstream_failure(resp, &meta).await);
        }
        let mut out = if stream {
            let conv = Arc::new(Mutex::new(SseToNdjson::new(flavor, &requested)));
            let tail = conv.clone();
            let body = proxy::tap(resp.bytes_stream(), st, r.estimated_tokens)
                .map_ok(move |b| conv.lock().unwrap().feed(&b))
                .chain(futures::stream::once(async move { Ok(tail.lock().unwrap().finish()) }))
                .map_ok(|lines| futures::stream::iter(lines.into_iter().map(Ok::<_, reqwest::Error>)))
                .try_flatten();
            let mut r = Response::new(Body::from_stream(body));
            r.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson"));
            r
        } else {
            let bytes = resp.bytes().await.map_err(proxy::upstream_error)?;
            st.usage = Some(proxy::usage_from_body(&bytes, r.estimated_tokens));
            st.finish().await;
            let v: Value = parse_json(&bytes)?;
            Json(ollama::chat_response_to_ollama(flavor, &requested, &v)).into_response()
        };
        proxy::apply_meta(out.headers_mut(), &meta);
        Ok(out)
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

pub async fn ollama_embed(State(s): State<AppState>, h: HeaderMap, raw: Bytes) -> Result<Response, OllamaError> {
    Ok(ollama_embedding(s, h, raw).await?)
}

async fn ollama_embedding(state: AppState, headers: HeaderMap, raw: Bytes) -> Result<Response, ApiError> {
    let mut obs = Some(Obs::new(
        &state.metrics,
        Task::Embedding.as_str(),
        Protocol::OllamaEmbed.as_str(),
    ));
    let res = async {
        let key = authenticate(&state, &headers)?;
        note_tenant(&mut obs, &key);
        let converted =
            ollama::embed_to_openai(&parse_json(&raw)?).map_err(|m| ApiError::bad_request("invalid_request", m))?;
        let r = prepare(
            &state,
            &key,
            Protocol::OllamaEmbed,
            Task::Embedding,
            converted,
            None,
            "/v1/embeddings",
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &r, &mut obs).await?;
        let resp = state
            .http
            .post(&r.url)
            .json(&r.upstream_body)
            .send()
            .await
            .map_err(proxy::upstream_error)?;
        let meta = r.meta("MISS");
        st.observe(resp.status().as_u16(), meta.cache_status);
        if !resp.status().is_success() {
            st.usage = Some(Usage::default());
            st.finish().await;
            return Ok(ollama_upstream_failure(resp, &meta).await);
        }
        let bytes = resp.bytes().await.map_err(proxy::upstream_error)?;
        st.usage = Some(proxy::usage_from_body(&bytes, r.estimated_tokens));
        st.finish().await;
        let v: Value = parse_json(&bytes)?;
        let mut out = Json(ollama::embed_response_to_ollama(&r.req.model, &v)).into_response();
        proxy::apply_meta(out.headers_mut(), &meta);
        Ok(out)
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

pub async fn ollama_tags(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, OllamaError> {
    let key = authenticate(&s, &headers)?;
    let now = ollama::now_rfc3339();
    let models: Vec<Value> = s
        .models
        .catalog()
        .into_iter()
        .filter(|m| matches!(m.task, Task::Chat | Task::Embedding) && key.allows_model(&m.name))
        .map(|m| json!({"name": m.name, "model": m.name, "modified_at": now, "size": 0, "digest": "", "details": {}}))
        .collect();
    Ok(Json(json!({"models": models})).into_response())
}

async fn ollama_upstream_failure(resp: reqwest::Response, meta: &Meta) -> Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = resp.text().await.unwrap_or_default();
    let mut out = (status, Json(json!({"error": text}))).into_response();
    proxy::apply_meta(out.headers_mut(), meta);
    out
}

fn new_request(
    protocol: Protocol,
    task: Task,
    model: String,
    stream: bool,
    body: Value,
    input_modalities: BTreeSet<Modality>,
) -> CanonicalRequest {
    CanonicalRequest {
        request_id: uuid::Uuid::now_v7().to_string(),
        protocol,
        task,
        model,
        stream,
        body,
        input_modalities,
        audio_bytes: None,
    }
}

fn inject_include_usage(body: &mut Value) {
    let opts = body
        .as_object_mut()
        .expect("json object")
        .entry("stream_options")
        .or_insert_with(|| json!({}));
    if let Some(o) = opts.as_object_mut() {
        o.insert("include_usage".into(), json!(true));
    } else {
        *opts = json!({"include_usage": true});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_usage_is_added_and_preserves_existing_options() {
        let mut v = json!({"stream_options": {"a": 1}});
        inject_include_usage(&mut v);
        assert_eq!(v["stream_options"], json!({"a": 1, "include_usage": true}));
        let mut v = json!({});
        inject_include_usage(&mut v);
        assert_eq!(v["stream_options"]["include_usage"], json!(true));
        let mut v = json!({"stream_options": null});
        inject_include_usage(&mut v);
        assert_eq!(v["stream_options"]["include_usage"], json!(true));
    }
}
