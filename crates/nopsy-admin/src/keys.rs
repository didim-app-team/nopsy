//! `VirtualKey` 조회(Step 8.1) 및 편집(Step 8.2). `KeyView`는 시크릿·해시 필드를 절대 포함하지 않는다.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use nopsy_common::VirtualKey;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    audit::emit_audit,
    auth::hash_secret,
    error::{AdminError, AdminJson},
    state::AdminState,
    usage::{format_yyyymmdd, sum_key_day, utc_date},
    valkey::RawUsageEntry,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeyView {
    pub key_id: String,
    pub tenant_id: String,
    pub allowed_models: Vec<String>,
    pub rpm_limit: u32,
    pub tpm_limit: u64,
    pub max_concurrent_streams: u32,
    pub daily_token_budget: Option<u64>,
    pub guard_policy_id: Option<String>,
    pub semantic_cache_enabled: bool,
    pub today_tokens: u64,
    pub today_requests: u64,
    pub today_cache_hits: u64,
    pub budget_used_ratio: Option<f64>,
    pub inflight: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeysListResponse {
    pub resource_version: Option<String>,
    pub keys: Vec<KeyView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeyDetailResponse {
    pub resource_version: Option<String>,
    pub key: KeyView,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CreateKeyRequest {
    #[serde(default)]
    pub key_id: Option<String>,
    pub tenant_id: String,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    pub rpm_limit: i64,
    pub tpm_limit: i64,
    pub max_concurrent_streams: i64,
    #[serde(default)]
    pub daily_token_budget: Option<i64>,
    #[serde(default)]
    pub guard_policy_id: Option<String>,
    #[serde(default)]
    pub semantic_cache_enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PatchKeyRequest {
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub rpm_limit: Option<i64>,
    #[serde(default)]
    pub tpm_limit: Option<i64>,
    #[serde(default)]
    pub max_concurrent_streams: Option<i64>,
    /// `Some(0)`이면 일 예산 무제한(`None`)으로 설정한다.
    #[serde(default)]
    pub daily_token_budget: Option<i64>,
    #[serde(default)]
    pub guard_policy_id: Option<String>,
    #[serde(default)]
    pub semantic_cache_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeyIssuedResponse {
    pub resource_version: String,
    pub key: KeyView,
    /// 발급·재발급 시 이 응답에서 단 한 번만 반환되는 평문 Bearer 토큰(`nopsy_<key_id>_<secret>`).
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeyDeletedResponse {
    pub resource_version: String,
    pub deleted: String,
}

pub fn if_match_header(headers: &HeaderMap) -> Option<&str> {
    headers.get(axum::http::header::IF_MATCH).and_then(|v| v.to_str().ok())
}

fn random_hex(n_bytes: usize) -> Result<String, AdminError> {
    let mut buf = vec![0u8; n_bytes];
    getrandom::fill(&mut buf).map_err(|e| AdminError::Unavailable(format!("rng failed: {e}")))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

async fn known_model_names(state: &AdminState) -> Result<HashSet<String>, AdminError> {
    let mut known = HashSet::new();
    for m in state.kube.read_catalog().await? {
        known.insert(m.name);
    }
    let (_, vms) = state.kube.read_virtual_models().await?;
    for vm in vms {
        known.insert(vm.name);
    }
    match state.kube.list_models().await {
        Ok(crs) => {
            for cr in crs {
                known.insert(cr.spec.served_model_name);
            }
        }
        Err(AdminError::NotFound(_)) => {}
        Err(e) => return Err(e),
    }
    Ok(known)
}

pub async fn enrich_key(
    vk: &VirtualKey,
    usage_entries: &[RawUsageEntry],
    today: &str,
    now_ms: u64,
    state: &AdminState,
) -> Result<KeyView, AdminError> {
    let day = sum_key_day(usage_entries, &vk.tenant_id, &vk.key_id, today);
    let inflight = state
        .valkey
        .key_inflight(&vk.tenant_id, &vk.key_id, now_ms)
        .await
        .map_err(AdminError::Unavailable)?;
    let budget_used_ratio = vk
        .daily_token_budget
        .filter(|b| *b > 0)
        .map(|b| day.total_tokens as f64 / b as f64);
    Ok(KeyView {
        key_id: vk.key_id.clone(),
        tenant_id: vk.tenant_id.clone(),
        allowed_models: vk.allowed_models.clone(),
        rpm_limit: vk.rpm_limit,
        tpm_limit: vk.tpm_limit,
        max_concurrent_streams: vk.max_concurrent_streams,
        daily_token_budget: vk.daily_token_budget,
        guard_policy_id: vk.guard_policy_id.clone(),
        semantic_cache_enabled: vk.semantic_cache_enabled,
        today_tokens: day.total_tokens,
        today_requests: day.requests,
        today_cache_hits: day.cache_hits,
        budget_used_ratio,
        inflight,
    })
}

fn validate_key_fields(
    tenant_id: &str,
    allowed_models: &[String],
    known: &HashSet<String>,
    rpm_limit: i64,
    tpm_limit: i64,
    max_concurrent_streams: i64,
    daily_token_budget: Option<i64>,
) -> Result<(u32, u64, u32, Option<u64>), Vec<String>> {
    let mut errs = Vec::new();
    if tenant_id.trim().is_empty() {
        errs.push("tenant_id must not be empty".into());
    }
    for m in allowed_models {
        if !known.contains(m) {
            errs.push(format!("unknown model `{m}` in allowed_models"));
        }
    }
    let rpm = match u32::try_from(rpm_limit) {
        Ok(v) if v >= 1 => v,
        _ => {
            errs.push("rpm_limit must be >= 1".into());
            0
        }
    };
    let tpm = match u64::try_from(tpm_limit) {
        Ok(v) if v >= 1 => v,
        _ => {
            errs.push("tpm_limit must be >= 1".into());
            0
        }
    };
    let streams = match u32::try_from(max_concurrent_streams) {
        Ok(v) if v >= 1 => v,
        _ => {
            errs.push("max_concurrent_streams must be >= 1".into());
            0
        }
    };
    let budget = match daily_token_budget {
        None | Some(0) => None,
        Some(b) if b > 0 => Some(b as u64),
        Some(_) => {
            errs.push("daily_token_budget must be >= 0".into());
            None
        }
    };
    if errs.is_empty() {
        Ok((rpm, tpm, streams, budget))
    } else {
        Err(errs)
    }
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/keys",
    responses(
        (status = 200, description = "Virtual keys list", body = KeysListResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn list_keys(State(state): State<AdminState>) -> Result<Json<KeysListResponse>, AdminError> {
    let (resource_version, raw_keys) = state.kube.read_keys().await?;
    let now_ms = (state.clock)();
    let today = format_yyyymmdd(utc_date(now_ms));
    let usage_entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;
    let mut keys = Vec::with_capacity(raw_keys.len());
    for vk in &raw_keys {
        keys.push(enrich_key(vk, &usage_entries, &today, now_ms, &state).await?);
    }
    Ok(Json(KeysListResponse { resource_version, keys }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/keys/{key_id}",
    params(("key_id" = String, Path, description = "Virtual key ID")),
    responses(
        (status = 200, description = "Virtual key detail", body = KeyDetailResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn get_key(
    State(state): State<AdminState>,
    Path(key_id): Path<String>,
) -> Result<Json<KeyDetailResponse>, AdminError> {
    let (resource_version, raw_keys) = state.kube.read_keys().await?;
    let vk = raw_keys
        .iter()
        .find(|k| k.key_id == key_id)
        .ok_or_else(|| AdminError::NotFound(format!("key `{key_id}` not found")))?;
    let now_ms = (state.clock)();
    let today = format_yyyymmdd(utc_date(now_ms));
    let usage_entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;
    let key = enrich_key(vk, &usage_entries, &today, now_ms, &state).await?;
    Ok(Json(KeyDetailResponse { resource_version, key }))
}

#[utoipa::path(
    post,
    path = "/api/admin/v1/keys",
    request_body = CreateKeyRequest,
    responses(
        (status = 201, description = "Key issued (token returned once)", body = KeyIssuedResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn create_key(
    State(state): State<AdminState>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<CreateKeyRequest>,
) -> Result<(StatusCode, Json<KeyIssuedResponse>), AdminError> {
    let (_, mut keys) = state.kube.read_keys().await?;
    let key_id = match req.key_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => format!("vk_{}", random_hex(8)?),
    };
    let mut errs = Vec::new();
    if key_id.len() > 64
        || !key_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        errs.push(format!("invalid key_id `{key_id}`"));
    }
    if keys.iter().any(|k| k.key_id == key_id) {
        errs.push(format!("duplicate key_id `{key_id}`"));
    }
    let known = known_model_names(&state).await?;
    let validated = validate_key_fields(
        &req.tenant_id,
        &req.allowed_models,
        &known,
        req.rpm_limit,
        req.tpm_limit,
        req.max_concurrent_streams,
        req.daily_token_budget,
    );
    let (rpm_limit, tpm_limit, max_concurrent_streams, daily_token_budget) = match validated {
        Ok(t) if errs.is_empty() => t,
        Ok(_) => return Err(AdminError::validation(errs)),
        Err(mut field_errs) => {
            errs.append(&mut field_errs);
            return Err(AdminError::validation(errs));
        }
    };

    let secret = random_hex(16)?;
    let token = format!("nopsy_{key_id}_{secret}");
    let vk = VirtualKey {
        key_id: key_id.clone(),
        tenant_id: req.tenant_id.trim().to_string(),
        secret_sha256: hash_secret(&secret),
        allowed_models: req.allowed_models,
        rpm_limit,
        tpm_limit,
        max_concurrent_streams,
        daily_token_budget,
        guard_policy_id: req.guard_policy_id.filter(|s| !s.trim().is_empty()),
        semantic_cache_enabled: req.semantic_cache_enabled,
        vault_roundtrip: true,
    };
    keys.push(vk.clone());
    let rv = state.kube.write_keys(if_match_header(&headers), &keys).await?;

    let now_ms = (state.clock)();
    emit_audit(&state.audit, now_ms, "create_key", "VirtualKey", &key_id, "ok");
    let today = format_yyyymmdd(utc_date(now_ms));
    let usage_entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;
    let view = enrich_key(&vk, &usage_entries, &today, now_ms, &state).await?;
    Ok((
        StatusCode::CREATED,
        Json(KeyIssuedResponse {
            resource_version: rv,
            key: view,
            token,
        }),
    ))
}

#[utoipa::path(
    patch,
    path = "/api/admin/v1/keys/{key_id}",
    params(("key_id" = String, Path, description = "Virtual key ID")),
    request_body = PatchKeyRequest,
    responses(
        (status = 200, description = "Key updated", body = KeyDetailResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn patch_key(
    State(state): State<AdminState>,
    Path(key_id): Path<String>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<PatchKeyRequest>,
) -> Result<Json<KeyDetailResponse>, AdminError> {
    let (_, mut keys) = state.kube.read_keys().await?;
    let idx = keys
        .iter()
        .position(|k| k.key_id == key_id)
        .ok_or_else(|| AdminError::NotFound(format!("key `{key_id}` not found")))?;

    let cur = &keys[idx];
    let allowed = req.allowed_models.unwrap_or_else(|| cur.allowed_models.clone());
    let rpm_in = req.rpm_limit.unwrap_or(i64::from(cur.rpm_limit));
    let tpm_in = req
        .tpm_limit
        .unwrap_or_else(|| i64::try_from(cur.tpm_limit).unwrap_or(i64::MAX));
    let streams_in = req
        .max_concurrent_streams
        .unwrap_or(i64::from(cur.max_concurrent_streams));
    let budget_in = match req.daily_token_budget {
        Some(v) => Some(v),
        None => cur.daily_token_budget.map(|b| i64::try_from(b).unwrap_or(i64::MAX)),
    };

    let known = known_model_names(&state).await?;
    let (rpm_limit, tpm_limit, max_concurrent_streams, daily_token_budget) =
        validate_key_fields(&cur.tenant_id, &allowed, &known, rpm_in, tpm_in, streams_in, budget_in)
            .map_err(AdminError::validation)?;

    let updated = VirtualKey {
        key_id: cur.key_id.clone(),
        tenant_id: cur.tenant_id.clone(),
        secret_sha256: cur.secret_sha256.clone(),
        allowed_models: allowed,
        rpm_limit,
        tpm_limit,
        max_concurrent_streams,
        daily_token_budget,
        guard_policy_id: match req.guard_policy_id {
            Some(s) if s.trim().is_empty() => None,
            Some(s) => Some(s),
            None => cur.guard_policy_id.clone(),
        },
        semantic_cache_enabled: req.semantic_cache_enabled.unwrap_or(cur.semantic_cache_enabled),
        vault_roundtrip: cur.vault_roundtrip,
    };
    keys[idx] = updated.clone();
    let rv = state.kube.write_keys(if_match_header(&headers), &keys).await?;

    let now_ms = (state.clock)();
    emit_audit(&state.audit, now_ms, "patch_key", "VirtualKey", &key_id, "ok");
    let today = format_yyyymmdd(utc_date(now_ms));
    let usage_entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;
    let view = enrich_key(&updated, &usage_entries, &today, now_ms, &state).await?;
    Ok(Json(KeyDetailResponse {
        resource_version: Some(rv),
        key: view,
    }))
}

#[utoipa::path(
    post,
    path = "/api/admin/v1/keys/{key_id}/rotate",
    params(("key_id" = String, Path, description = "Virtual key ID")),
    responses(
        (status = 200, description = "Key secret rotated (new token returned once)", body = KeyIssuedResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn rotate_key(
    State(state): State<AdminState>,
    Path(key_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<KeyIssuedResponse>, AdminError> {
    let (_, mut keys) = state.kube.read_keys().await?;
    let idx = keys
        .iter()
        .position(|k| k.key_id == key_id)
        .ok_or_else(|| AdminError::NotFound(format!("key `{key_id}` not found")))?;

    let secret = random_hex(16)?;
    let token = format!("nopsy_{key_id}_{secret}");
    keys[idx].secret_sha256 = hash_secret(&secret);
    let updated = keys[idx].clone();
    let rv = state.kube.write_keys(if_match_header(&headers), &keys).await?;

    let now_ms = (state.clock)();
    emit_audit(&state.audit, now_ms, "rotate_key", "VirtualKey", &key_id, "ok");
    let today = format_yyyymmdd(utc_date(now_ms));
    let usage_entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;
    let view = enrich_key(&updated, &usage_entries, &today, now_ms, &state).await?;
    Ok(Json(KeyIssuedResponse {
        resource_version: rv,
        key: view,
        token,
    }))
}

#[utoipa::path(
    delete,
    path = "/api/admin/v1/keys/{key_id}",
    params(("key_id" = String, Path, description = "Virtual key ID")),
    responses(
        (status = 200, description = "Key deleted", body = KeyDeletedResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn delete_key(
    State(state): State<AdminState>,
    Path(key_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<KeyDeletedResponse>, AdminError> {
    let (_, mut keys) = state.kube.read_keys().await?;
    let idx = keys
        .iter()
        .position(|k| k.key_id == key_id)
        .ok_or_else(|| AdminError::NotFound(format!("key `{key_id}` not found")))?;
    keys.remove(idx);
    let rv = state.kube.write_keys(if_match_header(&headers), &keys).await?;

    let now_ms = (state.clock)();
    emit_audit(&state.audit, now_ms, "delete_key", "VirtualKey", &key_id, "ok");
    Ok(Json(KeyDeletedResponse {
        resource_version: rv,
        deleted: key_id,
    }))
}
