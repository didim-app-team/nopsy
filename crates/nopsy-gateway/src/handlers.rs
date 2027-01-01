use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use nopsy_common::{
    CanonicalRequest, GuardrailAction, InflightGuard, Modality, ModelSpec, OutputGuard, Picked, Protocol, RoutingInfo,
    Task, Usage, VirtualKey, detect_modalities,
};
use serde_json::{Map, Value, json};

use crate::audit::{AuditCtx, SharedAction};
use crate::cache::policy::{self, Decision};
use crate::cache::record::SemanticWrite;
use crate::cache::record::{self as cache_record, CacheWrite};
use crate::cache::semantic::Lookup;
use crate::cache::store::{Entry, Kind, Tier};
use crate::error::ApiError;
use crate::guardrail;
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
    path: String,
    url: String,
    guardrail: GuardrailAction,
    /// 입력 검사에서 만든 출력 가드(Vault 보유). 응답 중계가 소비한다.
    output_guard: Option<Arc<dyn OutputGuard>>,
    /// 출력 검사 판정(감사 로그용 공유 핸들).
    output_action: SharedAction,
    upstream_body: Value,
    estimated_tokens: u64,
    /// 로컬 in-flight 가드. 승인되면 `Settlement`로 이동한다.
    inflight: Option<InflightGuard>,
    /// 아직 시도하지 않은 폴백 후보(우선순위 순).
    pending: VecDeque<ModelSpec>,
    routing: RoutingInfo,
}

impl Routed {
    fn meta(&self, cache_status: &'static str) -> Meta {
        Meta {
            request_id: self.req.request_id.clone(),
            resolved_model: self.resolved_model.clone(),
            pool: self.pool.clone(),
            guardrail: self.guardrail,
            // 폴백으로 생성된 응답은 요청 별칭의 캐시에 저장·조회하지 않는다(ARCHITECTURE §1.7).
            cache_status: if self.routing.fallback_attempts > 0 {
                "BYPASS"
            } else {
                cache_status
            },
        }
    }

    /// 선택된 모델·엔드포인트로 업스트림 요청 정보를 갱신한다.
    fn apply(&mut self, spec: &ModelSpec, picked: Picked) {
        let ep = picked.endpoint;
        self.upstream_body["model"] = json!(spec.name);
        self.url = format!("{}{}", ep.base_url.trim_end_matches('/'), self.path);
        self.resolved_model = spec.name.clone();
        self.pool = ep.pool.clone();
        self.inflight = picked.guard;
        self.routing.resolved_model = spec.name.clone();
        self.routing.endpoint_id = Some(ep.id);
        self.routing.npu_family = Some(ep.pool);
        self.routing.routing_mode = Some(picked.mode.to_string());
        self.routing.prefix_hash = picked.prefix_hash.map(|h| format!("{h:016x}"));
    }
}

/// 후보를 순서대로 훑어 엔드포인트를 가진 첫 모델을 고른다. 이미 선택된 모델(`from`)이 있으면 폴백으로 보고
/// 전환마다 `nopsy_model_fallbacks_total`을 올린다. 반환값의 `u32`는 건너뛴 후보 수(폴백 횟수)다.
fn out_ctx(state: &AppState, r: &mut Routed) -> Option<proxy::OutputCtx> {
    let guard = r.output_guard.take()?;
    Some(proxy::OutputCtx {
        guard,
        metrics: state.metrics.clone(),
        action: r.output_action.clone(),
    })
}

fn select_endpoint(
    state: &AppState,
    req: &CanonicalRequest,
    pending: &mut VecDeque<ModelSpec>,
    from: Option<String>,
) -> Option<(ModelSpec, Picked, u32)> {
    let mut prev = from;
    let mut hops = 0;
    while let Some(spec) = pending.pop_front() {
        if let Some(p) = &prev {
            state.metrics.model_fallback(p, &spec.name);
            hops += 1;
        }
        match state.endpoints.pick(&spec, req) {
            Some(picked) => return Some((spec, picked, hops)),
            None => prev = Some(spec.name.clone()),
        }
    }
    None
}

/// 업스트림을 호출한다. 응답 헤더 전 실패(연결 오류·타임아웃·`429`·`5xx`)는 다음 후보로 폴백하고,
/// 그 외 `4xx`는 그대로 반환한다.
async fn dispatch(
    state: &AppState,
    r: &mut Routed,
    st: &mut Settlement,
    build: impl Fn(&Routed) -> Result<reqwest::RequestBuilder, ApiError>,
) -> Result<reqwest::Response, ApiError> {
    loop {
        let result = build(r)?.send().await;
        let retriable = match &result {
            Err(_) => true,
            Ok(resp) => resp.status().as_u16() == 429 || resp.status().is_server_error(),
        };
        if retriable && !r.pending.is_empty() {
            // 폴백 모델의 엔드포인트 선택(Prefix-Affinity)에 본문이 필요하므로 잠시 되돌려 놓는다.
            r.req.body = std::mem::take(&mut r.upstream_body);
            let next = select_endpoint(state, &r.req, &mut r.pending, Some(r.resolved_model.clone()));
            r.upstream_body = std::mem::take(&mut r.req.body);
            if let Some((spec, picked, hops)) = next {
                r.routing.fallback_attempts += hops;
                r.apply(&spec, picked);
                st.set_model(&spec.name);
                if let Some(a) = st.obs.as_mut().and_then(|o| o.audit.as_mut()) {
                    a.routing = r.routing.clone();
                }
                continue;
            }
        }
        return result.map_err(proxy::upstream_error);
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
    r: &mut Routed,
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
    st.guard = r.inflight.take();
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
    headers: &HeaderMap,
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
    req.tenant_id = key.tenant_id.clone();
    req.vault_roundtrip = key.vault_roundtrip;
    req.route_hint = headers
        .get("x-nopsy-route-hint")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let mut estimated_tokens = state.estimator.estimate_input_tokens(&req);
    let resolution = state.models.resolve(&req, estimated_tokens)?;
    let mut pending: VecDeque<ModelSpec> = resolution.candidates.into();
    if let Some(o) = obs.as_mut()
        && let Some(first) = pending.front()
    {
        o.model = first.name.clone();
    }
    if req.input_modalities.contains(&Modality::Image) {
        // 라우팅 검증 뒤·가드레일 앞: 이미지 한도/SSRF 검사 후 원격 URL을 `data:`로 인라인한다.
        let limits = pending
            .front()
            .and_then(|m| m.mm_limits)
            .unwrap_or(crate::media::DEFAULT_LIMITS);
        let infos = crate::media::validate_images(&state.media, &limits, &mut req.body).await?;
        // 고정 보수 추정(이미지당 IMAGE_TOKENS)을 헤더 해상도 기반 값으로 정밀화한다.
        let precise: u64 = infos.iter().map(|i| i.tokens()).sum();
        estimated_tokens =
            estimated_tokens.saturating_sub(infos.len() as u64 * crate::estimator::IMAGE_TOKENS) + precise;
    }
    let verdict = state.guardrail.check_input(&mut req).await;
    let guardrail = verdict.action;
    state.metrics.guardrail_action("input", guardrail.as_str());
    let output_action = SharedAction::default();
    if state.audit.enabled()
        && let Some(o) = obs.as_mut()
    {
        o.audit = Some(AuditCtx {
            sink: state.audit.clone(),
            request_id: req.request_id.clone(),
            key_id: key.key_id.clone(),
            model_alias: req.model.clone(),
            input_action: guardrail,
            output_action: output_action.clone(),
            triggered: verdict.triggered.iter().map(|s| s.to_string()).collect(),
            ml_score: verdict.ml_score,
            scan_latency_us: verdict.scan_latency_us,
            routing: RoutingInfo {
                requested_model: req.model.clone(),
                ..RoutingInfo::default()
            },
        });
    }
    if guardrail == GuardrailAction::Blocked {
        return Err(ApiError::bad_request(
            "input_policy_violation",
            "request blocked by guardrail",
        ));
    }
    let first_name = pending.front().map(|m| m.name.clone()).unwrap_or_default();
    let (spec, picked, hops) =
        select_endpoint(state, &req, &mut pending, None).ok_or_else(|| ApiError::no_endpoint(&first_name))?;
    if let Some(o) = obs.as_mut() {
        o.model = spec.name.clone();
    }

    let mut upstream_body = std::mem::take(&mut req.body);
    if stream {
        inject_include_usage(&mut upstream_body);
    }
    let mut routed = Routed {
        resolved_model: String::new(),
        pool: String::new(),
        path: path.to_string(),
        url: String::new(),
        guardrail,
        output_action,
        output_guard: verdict
            .output
            .filter(|_| matches!(task, Task::Chat | Task::AudioTranscription)),
        upstream_body,
        estimated_tokens,
        inflight: None,
        pending,
        routing: RoutingInfo {
            requested_model: req.model.clone(),
            route_rule: resolution.route_rule,
            fallback_attempts: hops,
            ..RoutingInfo::default()
        },
        req,
    };
    routed.apply(&spec, picked);
    if let Some(a) = obs.as_mut().and_then(|o| o.audit.as_mut()) {
        a.routing = routed.routing.clone();
    }
    Ok(routed)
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
        let mut r = prepare(
            &state,
            &key,
            &headers,
            protocol,
            task,
            parse_json(&raw)?,
            None,
            path,
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &mut r, &mut obs).await?;
        // 캐시 판정: 쿼터 승인 뒤에 조회하므로 RPM·동시성 한도는 적중에도 적용된다.
        let default_settings = crate::cache::CacheSettings::default();
        let subject = policy::CacheSubject {
            tenant_id: key.tenant_id.clone(),
            guard_policy_id: key.guard_policy_id.clone(),
            semantic_cache_enabled: key.semantic_cache_enabled,
        };
        let decision = policy::decide(&policy::Ctx {
            settings: state.cache.as_ref().map_or(&default_settings, |c| &c.settings),
            subject: &subject,
            headers: &headers,
            req: &r.req,
            body: &r.upstream_body,
            guardrail: r.guardrail,
            fallback_hops: r.routing.fallback_attempts,
        });
        let mut status = "MISS";
        let mut cache_write = None;
        match decision {
            Decision::Bypass(_) => status = "BYPASS",
            Decision::Eligible(plan) => {
                if let Some(cache) = &state.cache {
                    if let Some((entry, tier)) = cache.get(&plan.key).await {
                        return Ok(cache_hit(&r, st, entry, tier).await);
                    }
                    let mut semantic_write = None;
                    if let (Some(sem), Some(q)) = (&state.semantic, &plan.semantic) {
                        match sem.lookup(q).await {
                            Lookup::Hit(entry) => return Ok(cache_hit(&r, st, entry, Tier::L3).await),
                            Lookup::Miss(embedding) => {
                                semantic_write = embedding.map(|embedding| SemanticWrite {
                                    cache: sem.clone(),
                                    ns: q.ns.clone(),
                                    model_alias: r.req.model.clone(),
                                    embedding,
                                });
                            }
                        }
                    }
                    cache_write = Some(CacheWrite {
                        cache: cache.clone(),
                        key: plan.key,
                        task,
                        semantic: semantic_write,
                    });
                }
            }
        }
        let resp = dispatch(&state, &mut r, &mut st, |r| {
            Ok(state.http.post(&r.url).json(&r.upstream_body))
        })
        .await?;
        // 폴백이 일어났다면 1순위가 아닌 모델의 응답이므로 적재하지 않는다.
        let cache_write = cache_write.filter(|_| r.routing.fallback_attempts == 0);
        let meta = r.meta(status);
        proxy::relay_settled(resp, meta, st, r.estimated_tokens, out_ctx(&state, &mut r), cache_write).await
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

/// 캐시 적중 응답. 쿼터는 토큰을 환불하고 `requests`·`cache_hits`만 집계한다.
async fn cache_hit(r: &Routed, mut st: Settlement, entry: Entry, tier: Tier) -> Response {
    let mut meta = r.meta(tier.status());
    meta.pool = "cache".into();
    st.cache_hit = true;
    st.usage = None;
    st.observe(200, tier.status());
    st.finish().await;
    let mut out = match entry.kind {
        Kind::Json => {
            let mut o = Response::new(Body::from(entry.body));
            o.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            o
        }
        Kind::Sse => {
            let chunks = cache_record::replay_chunks(&entry.body);
            let mut o = Response::new(Body::from_stream(futures::stream::iter(
                chunks.into_iter().map(Ok::<_, std::io::Error>),
            )));
            o.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            o
        }
    };
    proxy::apply_meta(out.headers_mut(), &meta);
    out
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
        if audio_bytes > state.max_audio_upload_bytes as u64 {
            return Err(ApiError::bad_request(
                "audio_too_large",
                format!("audio exceeds {} bytes", state.max_audio_upload_bytes),
            ));
        }
        for (_, filename, _, data) in parts.iter().filter(|p| p.1.is_some()) {
            crate::media::audio::validate_audio(filename.as_deref().unwrap_or_default(), &data[..data.len().min(16)])?;
        }
        // 가드레일·라우팅에는 파일 바이트를 제외한 텍스트 필드만 전달한다.
        let text_fields: Map<String, Value> = parts
            .iter()
            .filter(|p| p.1.is_none())
            .map(|p| (p.0.clone(), json!(String::from_utf8_lossy(&p.3))))
            .collect();
        let mut r = prepare(
            &state,
            &key,
            &headers,
            Protocol::OpenAiAudio,
            Task::AudioTranscription,
            Value::Object(text_fields),
            Some(audio_bytes),
            "/v1/audio/transcriptions",
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &mut r, &mut obs).await?;

        let resp = dispatch(&state, &mut r, &mut st, |r| {
            let mut form = reqwest::multipart::Form::new();
            for (name, filename, ctype, data) in parts.iter().cloned() {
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
            Ok(state.http.post(&r.url).multipart(form))
        })
        .await?;
        let meta = r.meta("BYPASS");
        proxy::relay_settled(resp, meta, st, r.estimated_tokens, out_ctx(&state, &mut r), None).await
    }
    .await;
    res.map_err(|e| rejected(&mut obs, e))
}

pub async fn models(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let key = authenticate(&s, &headers)?;
    let catalog = s.models.catalog();
    let mut data: Vec<Value> = catalog
        .iter()
        .filter(|m| key.allows_model(&m.name))
        .map(|m| {
            json!({"id": m.name, "object": "model", "owned_by": "nopsy",
                   "x_nopsy_task": m.task.as_str(), "x_nopsy_modalities": m.modalities})
        })
        .collect();
    for v in s.models.virtual_models().iter().filter(|v| key.allows_model(&v.name)) {
        // 가상 모델이 받을 수 있는 입력은 타깃 모델들이 지원하는 모달리티의 합집합이다.
        let mut modalities: BTreeSet<Modality> = BTreeSet::from([Modality::Text]);
        for t in v
            .default_targets
            .iter()
            .chain(v.rules.iter().flat_map(|r| r.targets.iter()))
        {
            if let Some(m) = catalog.iter().find(|m| m.name == t.model) {
                modalities.extend(m.modalities.iter().copied());
            }
        }
        data.push(json!({"id": v.name, "object": "model", "owned_by": "nopsy",
                         "x_nopsy_task": v.task.as_str(), "x_nopsy_modalities": modalities, "x_nopsy_virtual": true}));
    }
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
        let mut r = prepare(
            &state,
            &key,
            &headers,
            protocol,
            Task::Chat,
            converted,
            None,
            "/v1/chat/completions",
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &mut r, &mut obs).await?;
        let resp = dispatch(&state, &mut r, &mut st, |r| {
            Ok(state.http.post(&r.url).json(&r.upstream_body))
        })
        .await?;
        let requested = r.req.model.clone();
        let out_ctx = out_ctx(&state, &mut r);
        let mut meta = r.meta("MISS");
        st.observe(resp.status().as_u16(), meta.cache_status);
        if !resp.status().is_success() {
            st.usage = Some(Usage::default());
            st.finish().await;
            return Ok(ollama_upstream_failure(resp, &meta).await);
        }
        let mut out = if stream {
            let conv = Arc::new(Mutex::new(SseToNdjson::new(flavor, &requested)));
            let tail = conv.clone();
            let upstream = match out_ctx {
                Some(o) => guardrail::sse::guard_stream(resp.bytes_stream(), o.guard, move |a| {
                    o.metrics.guardrail_action("output", a.as_str());
                    o.action.merge(a);
                })
                .boxed(),
                None => resp.bytes_stream().boxed(),
            };
            let body = proxy::tap(upstream, st, r.estimated_tokens)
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
            let mut v: Value = parse_json(&bytes)?;
            if let Some(o) = out_ctx {
                let action = guardrail::guard_json(o.guard.as_ref(), &mut v);
                o.metrics.guardrail_action("output", action.as_str());
                o.action.merge(action);
                if action == GuardrailAction::Blocked {
                    st.finish().await;
                    return Err(proxy::blocked_error());
                }
                meta.guardrail = meta.guardrail.merge(action);
            }
            st.finish().await;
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
        let mut r = prepare(
            &state,
            &key,
            &headers,
            Protocol::OllamaEmbed,
            Task::Embedding,
            converted,
            None,
            "/v1/embeddings",
            &mut obs,
        )
        .await?;
        let mut st = admit(&state, &key, &mut r, &mut obs).await?;
        let resp = dispatch(&state, &mut r, &mut st, |r| {
            Ok(state.http.post(&r.url).json(&r.upstream_body))
        })
        .await?;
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
        tenant_id: String::new(),
        route_hint: None,
        vault_roundtrip: true,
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
