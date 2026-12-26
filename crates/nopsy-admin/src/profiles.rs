//! RBLN Profiler 진단 세션 API (ARCHITECTURE.md §1.13, §3.12).

use std::time::Duration;

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use kube::ResourceExt;
use nopsy_operator::{
    crd::{NopsyModel, TaskKind},
    profile::{
        NopsyProfile, NopsyProfileSpec, ProfilePhase, SESSION_NAME, WARMUP_ANNOTATION, role_replicas, validate_session,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use crate::{audit::emit_audit, error::AdminError, state::AdminState};

const CAPTURED_ANNOTATION: &str = "nopsy.ai/profile-captured";
const WARMUP_COUNT: usize = 4;

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProfileRequest {
    pub model: String,
    pub role: String,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileView {
    pub name: String,
    pub model: String,
    pub role: String,
    pub phase: String,
    pub mode: Option<String>,
    pub pod: Option<String>,
    pub warmup_done: bool,
    pub captured: bool,
    pub message: Option<String>,
    pub needs_confirm: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfilesResponse {
    pub profiles: Vec<ProfileView>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CaptureRequest {
    pub request: Value,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CaptureResponse {
    pub response: Value,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileFilesResponse {
    pub files: Vec<String>,
}

fn view(p: &NopsyProfile, needs_confirm: bool) -> ProfileView {
    let st = p.status.clone().unwrap_or_default();
    let anns = p.metadata.annotations.clone().unwrap_or_default();
    ProfileView {
        name: p.name_any(),
        model: p.spec.model.clone(),
        role: p.spec.role.clone(),
        phase: format!("{:?}", st.phase),
        mode: st.mode.map(|m| format!("{m:?}").to_lowercase()),
        pod: st.pod,
        warmup_done: anns.get(WARMUP_ANNOTATION).is_some_and(|v| v == "4"),
        captured: anns.contains_key(CAPTURED_ANNOTATION),
        message: st.message,
        needs_confirm,
    }
}

fn phase_name(phase: ProfilePhase) -> &'static str {
    match phase {
        ProfilePhase::Pending => "Pending",
        ProfilePhase::Preparing => "Preparing",
        ProfilePhase::Ready => "Ready",
        ProfilePhase::Failed => "Failed",
    }
}

#[utoipa::path(get, path = "/api/admin/v1/profiles", responses((status = 200, body = ProfilesResponse)))]
pub async fn list_profiles(State(state): State<AdminState>) -> Result<Json<ProfilesResponse>, AdminError> {
    let items = state.kube.list_profiles().await?;
    let mut profiles = Vec::new();
    for p in items {
        let needs = needs_confirm(&state, &p.spec.model, &p.spec.role)
            .await
            .unwrap_or(false);
        let mut v = view(&p, needs);
        v.phase = phase_name(p.status.as_ref().map(|s| s.phase).unwrap_or_default()).into();
        profiles.push(v);
    }
    Ok(Json(ProfilesResponse { profiles }))
}

#[utoipa::path(get, path = "/api/admin/v1/profiles/{name}", responses((status = 200, body = ProfileView)))]
pub async fn get_profile(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<ProfileView>, AdminError> {
    let p = state.kube.get_profile(&name).await?;
    let needs = needs_confirm(&state, &p.spec.model, &p.spec.role)
        .await
        .unwrap_or(false);
    let mut v = view(&p, needs);
    v.phase = phase_name(p.status.as_ref().map(|s| s.phase).unwrap_or_default()).into();
    Ok(Json(v))
}

async fn needs_confirm(state: &AdminState, model: &str, role: &str) -> Result<bool, AdminError> {
    let nm = state.kube.get_model(model).await?;
    let Some(role) = nopsy_operator::profile::parse_role(role) else {
        return Ok(false);
    };
    Ok(role_replicas(&nm, role) <= 1)
}

pub fn safe_pb(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains("..") || !name.ends_with(".pb") {
        return false;
    }
    name.split('/').all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    })
}

#[utoipa::path(post, path = "/api/admin/v1/profiles", request_body = CreateProfileRequest, responses((status = 201, body = ProfileView)))]
pub async fn create_profile(
    State(state): State<AdminState>,
    Json(req): Json<CreateProfileRequest>,
) -> Result<(StatusCode, Json<ProfileView>), AdminError> {
    let existing = state.kube.list_profiles().await?;
    let model = state.kube.get_model(&req.model).await.ok();
    let spec = NopsyProfileSpec {
        model: req.model.clone(),
        role: req.role.clone(),
        ttl_seconds: 1800,
    };
    validate_session(&spec, model.as_ref(), existing.len()).map_err(AdminError::validation)?;
    let nm = model.expect("validated");
    let role = nopsy_operator::profile::parse_role(&req.role).unwrap();
    if role_replicas(&nm, role) <= 1 && req.confirm.as_deref() != Some(req.model.as_str()) {
        return Err(AdminError::validation(vec![
            "confirm must equal the model name when profiling stops the last replica".into(),
        ]));
    }
    let mut cr = NopsyProfile::new(SESSION_NAME, spec);
    cr.metadata.namespace = Some(state.kube.namespace.clone());
    let created = state.kube.create_profile(&cr).await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "create_profile",
        "NopsyProfile",
        SESSION_NAME,
        "ok",
    );
    let mut v = view(&created, role_replicas(&nm, role) <= 1);
    v.phase = "Pending".into();
    Ok((StatusCode::CREATED, Json(v)))
}

#[utoipa::path(delete, path = "/api/admin/v1/profiles/{name}", responses((status = 200, description = "deleted")))]
pub async fn delete_profile(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, AdminError> {
    state.kube.delete_profile(&name).await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "delete_profile",
        "NopsyProfile",
        &name,
        "ok",
    );
    Ok(Json(json!({ "deleted": name })))
}

#[utoipa::path(post, path = "/api/admin/v1/profiles/{name}/warmup", responses((status = 200, body = ProfileView)))]
pub async fn warmup_profile(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<ProfileView>, AdminError> {
    let p = ready_profile(&state, &name).await?;
    let nm = state.kube.get_model(&p.spec.model).await?;
    let (ip, port) = endpoint(&state, &p).await?;
    let path = task_path(nm.spec.task);
    for i in 0..WARMUP_COUNT {
        let body = warmup_body(&nm, i);
        let (code, _) = http_json(&ip, port, "POST", path, Some(body)).await?;
        if code >= 300 {
            return Err(AdminError::Unavailable(format!("warmup request failed: {code}")));
        }
    }
    state.kube.annotate_profile(&name, WARMUP_ANNOTATION, "4").await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "warmup_profile",
        "NopsyProfile",
        &name,
        "ok",
    );
    get_profile(State(state), Path(name)).await
}

#[utoipa::path(post, path = "/api/admin/v1/profiles/{name}/capture", request_body = CaptureRequest, responses((status = 200, body = CaptureResponse)))]
pub async fn capture_profile(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    Json(req): Json<CaptureRequest>,
) -> Result<Json<CaptureResponse>, AdminError> {
    let p = ready_profile(&state, &name).await?;
    let warmed = p
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(WARMUP_ANNOTATION))
        .is_some_and(|v| v == "4");
    if !warmed {
        return Err(AdminError::validation(vec!["warmup must finish before capture".into()]));
    }
    let nm = state.kube.get_model(&p.spec.model).await?;
    let (ip, port) = endpoint(&state, &p).await?;
    let (code, _) = http_json(&ip, port, "POST", "/start_profile", None).await?;
    if code >= 300 {
        return Err(AdminError::Unavailable(format!("start_profile failed: {code}")));
    }
    let (code, bytes) = http_json(&ip, port, "POST", task_path(nm.spec.task), Some(req.request)).await?;
    let stop = http_json(&ip, port, "POST", "/stop_profile", None).await;
    if code >= 300 {
        let _ = stop;
        return Err(AdminError::Unavailable(format!("profile request failed: {code}")));
    }
    let (stop_code, _) = stop?;
    if stop_code >= 300 {
        return Err(AdminError::Unavailable(format!("stop_profile failed: {stop_code}")));
    }
    state.kube.annotate_profile(&name, CAPTURED_ANNOTATION, "1").await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "capture_profile",
        "NopsyProfile",
        &name,
        "ok",
    );
    let response = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Json(CaptureResponse { response }))
}

#[utoipa::path(get, path = "/api/admin/v1/profiles/{name}/files", responses((status = 200, body = ProfileFilesResponse)))]
pub async fn list_profile_files(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<ProfileFilesResponse>, AdminError> {
    let p = captured_profile(&state, &name).await?;
    let (ip, port) = file_endpoint(&state, &p).await?;
    let (code, bytes) = http_json(&ip, port, "GET", "/files", None).await?;
    if code >= 300 {
        return Err(AdminError::Unavailable(format!("file list failed: {code}")));
    }
    let files: Vec<String> = serde_json::from_slice(&bytes).unwrap_or_default();
    Ok(Json(ProfileFilesResponse {
        files: files.into_iter().filter(|f| safe_pb(f)).collect(),
    }))
}

pub async fn download_profile_file(
    State(state): State<AdminState>,
    Path((name, file)): Path<(String, String)>,
) -> Result<Response, AdminError> {
    if !safe_pb(&file) {
        return Err(AdminError::BadRequest("file must be a .pb name".into()));
    }
    let p = captured_profile(&state, &name).await?;
    let (ip, port) = file_endpoint(&state, &p).await?;
    let encoded = file
        .split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-' {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    let (code, bytes) = http_bytes(&ip, port, "GET", &format!("/files/{encoded}"), None).await?;
    if code >= 300 {
        return Err(AdminError::NotFound(file));
    }
    emit_audit(
        &state.audit,
        (state.clock)(),
        "download_profile",
        "NopsyProfile",
        &name,
        "ok",
    );
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"trace.pb\""),
        ],
        Body::from(bytes),
    )
        .into_response())
}

async fn ready_profile(state: &AdminState, name: &str) -> Result<NopsyProfile, AdminError> {
    let p = state.kube.get_profile(name).await?;
    if p.status.as_ref().map(|s| s.phase) != Some(ProfilePhase::Ready) {
        return Err(AdminError::validation(vec!["profile session is not Ready".into()]));
    }
    Ok(p)
}

async fn captured_profile(state: &AdminState, name: &str) -> Result<NopsyProfile, AdminError> {
    let p = ready_profile(state, name).await?;
    if !p
        .metadata
        .annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(CAPTURED_ANNOTATION))
    {
        return Err(AdminError::validation(vec![
            "files are available after stop_profile returns".into(),
        ]));
    }
    Ok(p)
}

async fn endpoint(state: &AdminState, p: &NopsyProfile) -> Result<(String, u16), AdminError> {
    let st = p.status.clone().unwrap_or_default();
    let pod = st
        .pod
        .ok_or_else(|| AdminError::Unavailable("profile pod missing".into()))?;
    let port = st.vllm_port.unwrap_or(8000);
    Ok((state.kube.pod_ip(&pod).await?, port))
}

async fn file_endpoint(state: &AdminState, p: &NopsyProfile) -> Result<(String, u16), AdminError> {
    let st = p.status.clone().unwrap_or_default();
    let pod = st
        .pod
        .ok_or_else(|| AdminError::Unavailable("profile pod missing".into()))?;
    let port = st.file_port.unwrap_or(8081);
    Ok((state.kube.pod_ip(&pod).await?, port))
}

fn task_path(task: TaskKind) -> &'static str {
    match task {
        TaskKind::Chat => "/v1/chat/completions",
        TaskKind::Embedding => "/v1/embeddings",
        TaskKind::Rerank => "/v1/rerank",
        TaskKind::AudioTranscription => "/v1/audio/transcriptions",
    }
}

fn warmup_body(nm: &NopsyModel, i: usize) -> Value {
    let model = nm.spec.served_model_name.clone();
    let text = format!("profile warmup {i}");
    match nm.spec.task {
        TaskKind::Chat => json!({
            "model": model,
            "messages": [{"role": "user", "content": text}],
            "max_tokens": 8,
            "temperature": 0
        }),
        TaskKind::Embedding => json!({ "model": model, "input": text }),
        TaskKind::Rerank => json!({ "model": model, "query": text, "documents": ["warmup document"] }),
        TaskKind::AudioTranscription => json!({ "model": model, "prompt": text }),
    }
}

async fn http_json(
    ip: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Vec<u8>), AdminError> {
    http_bytes(ip, port, method, path, body).await
}

async fn http_bytes(
    ip: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Vec<u8>), AdminError> {
    let url = format!("http://{ip}:{port}{path}");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| AdminError::Unavailable(e.to_string()))?;
    let mut req = match method {
        "GET" => client.get(&url),
        _ => client.post(&url),
    };
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req.send().await.map_err(|e| AdminError::Unavailable(e.to_string()))?;
    let code = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| AdminError::Unavailable(e.to_string()))?
        .to_vec();
    Ok((code, bytes))
}
