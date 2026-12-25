use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use nopsy_operator::{
    defrag::{DefragConfig, parse_and_validate_defrag, validate_defrag},
    inventory::{
        DEFRAG_KEY, ProductSpec, SPECS_KEY, builtin_specs, merge_specs, parse_and_validate_specs, validate_specs,
    },
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    audit::emit_audit,
    error::{AdminError, AdminJson},
    state::AdminState,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayConfigResponse {
    pub present: bool,
    pub config: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementSpecsResponse {
    pub resource_version: Option<String>,
    #[schema(value_type = Vec<crate::openapi::ProductSpecSchema>)]
    pub effective: Vec<serde_json::Value>,
    #[schema(value_type = Vec<crate::openapi::ProductSpecSchema>)]
    pub overrides: Vec<serde_json::Value>,
    #[schema(value_type = Vec<crate::openapi::ProductSpecSchema>)]
    pub defaults: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PutPlacementSpecsRequest {
    #[schema(value_type = Vec<crate::openapi::ProductSpecSchema>)]
    pub products: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementDefragView {
    pub enabled: bool,
    pub max_moves: usize,
    pub min_available: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementDefragResponse {
    pub resource_version: Option<String>,
    pub from_configmap: bool,
    pub defrag: PlacementDefragView,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PutPlacementDefragRequest {
    pub enabled: bool,
    pub max_moves: i64,
    pub min_available: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MoveModelRequest {
    pub cards: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MoveModelResponse {
    pub name: String,
    pub revision: u64,
    pub cards: Vec<String>,
    pub resource_version: Option<String>,
}

fn if_match(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("if-match")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
}

fn mask_url_credentials(raw: &str) -> String {
    let Some(scheme_sep) = raw.find("://") else {
        return raw.to_string();
    };
    let rest = &raw[scheme_sep + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at_pos) = authority.rfind('@') else {
        return raw.to_string();
    };
    let host_and_path = &rest[at_pos + 1..];
    format!("{}://***@{host_and_path}", &raw[..scheme_sep])
}

fn is_secret_key_name(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "secret" | "password" | "passwd" | "api_key" | "apikey" | "bearer_token" | "client_secret"
    ) || k.ends_with("_secret")
        || k.ends_with("_password")
        || k.ends_with("_api_key")
}

fn redact_value(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_secret_key_name(k) {
                    if v.is_string() {
                        *v = serde_json::Value::String("***".into());
                    }
                } else if let serde_json::Value::String(s) = v {
                    if s.contains("://") && s.contains('@') {
                        *s = mask_url_credentials(s);
                    }
                } else {
                    redact_value(v);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_value(item);
            }
        }
        _ => {}
    }
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/config/gateway",
    responses(
        (status = 200, description = "Redacted gateway configuration", body = GatewayConfigResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_gateway_config(State(state): State<AdminState>) -> Result<Json<GatewayConfigResponse>, AdminError> {
    let Some(path) = state.gateway_config_file.as_ref() else {
        return Ok(Json(GatewayConfigResponse {
            present: false,
            config: serde_json::json!({}),
        }));
    };
    if !path.exists() {
        return Ok(Json(GatewayConfigResponse {
            present: false,
            config: serde_json::json!({}),
        }));
    }
    let raw =
        std::fs::read_to_string(path).map_err(|e| AdminError::Unavailable(format!("read gateway config: {e}")))?;
    let mut val: serde_json::Value =
        serde_yaml::from_str(&raw).map_err(|e| AdminError::Unavailable(format!("parse gateway config: {e}")))?;
    redact_value(&mut val);
    Ok(Json(GatewayConfigResponse {
        present: true,
        config: val,
    }))
}

fn build_specs_response(
    resource_version: Option<String>,
    overrides_yaml: Option<&str>,
    overrides: Vec<ProductSpec>,
) -> Result<PlacementSpecsResponse, AdminError> {
    let defaults = builtin_specs();
    let effective = merge_specs(defaults.clone(), overrides_yaml);
    let to_vals = |items: Vec<ProductSpec>| -> Result<Vec<serde_json::Value>, AdminError> {
        items
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| AdminError::Unavailable(format!("serialize product spec: {e}")))
    };
    Ok(PlacementSpecsResponse {
        resource_version,
        effective: to_vals(effective)?,
        overrides: to_vals(overrides)?,
        defaults: to_vals(defaults)?,
    })
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/placement/specs",
    responses(
        (status = 200, description = "Placement product specs", body = PlacementSpecsResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_placement_specs(State(state): State<AdminState>) -> Result<Json<PlacementSpecsResponse>, AdminError> {
    let (rv, data) = state.kube.read_placement_cm().await?;
    let raw_opt = data.get(SPECS_KEY).map(String::as_str);
    let overrides = match raw_opt {
        Some(raw) if !raw.trim().is_empty() => parse_and_validate_specs(raw)
            .map_err(|errs| AdminError::Unavailable(format!("invalid products.yaml: {}", errs.join("; "))))?,
        _ => Vec::new(),
    };
    Ok(Json(build_specs_response(rv, raw_opt, overrides)?))
}

#[utoipa::path(
    put,
    path = "/api/admin/v1/placement/specs",
    request_body = PutPlacementSpecsRequest,
    params(("If-Match" = Option<String>, Header, description = "Optimistic concurrency resourceVersion")),
    responses(
        (status = 200, description = "Updated placement product specs", body = PlacementSpecsResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn put_placement_specs(
    State(state): State<AdminState>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<PutPlacementSpecsRequest>,
) -> Result<Json<PlacementSpecsResponse>, AdminError> {
    let parsed: Vec<ProductSpec> = req
        .products
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AdminError::validation(vec![format!("invalid product spec: {e}")]))?;
    validate_specs(&parsed).map_err(AdminError::validation)?;

    let yaml =
        serde_yaml::to_string(&parsed).map_err(|e| AdminError::Unavailable(format!("serialize products.yaml: {e}")))?;
    let new_rv = state
        .kube
        .write_placement_cm_key(if_match(&headers), SPECS_KEY, yaml.clone())
        .await?;

    emit_audit(
        &state.audit,
        (state.clock)(),
        "put_placement_specs",
        "ConfigMap",
        &state.kube.placement_specs_cm,
        "ok",
    );

    Ok(Json(build_specs_response(Some(new_rv), Some(&yaml), parsed)?))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/placement/defrag",
    responses(
        (status = 200, description = "Placement defrag settings", body = PlacementDefragResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_placement_defrag(
    State(state): State<AdminState>,
) -> Result<Json<PlacementDefragResponse>, AdminError> {
    let (rv, data) = state.kube.read_placement_cm().await?;
    let (from_configmap, cfg) = match data.get(DEFRAG_KEY) {
        Some(raw) if !raw.trim().is_empty() => (
            true,
            parse_and_validate_defrag(raw)
                .map_err(|errs| AdminError::Unavailable(format!("invalid defrag.yaml: {}", errs.join("; "))))?,
        ),
        _ => (false, DefragConfig::default()),
    };
    Ok(Json(PlacementDefragResponse {
        resource_version: rv,
        from_configmap,
        defrag: PlacementDefragView {
            enabled: cfg.enabled,
            max_moves: cfg.max_moves,
            min_available: cfg.min_available,
        },
    }))
}

#[utoipa::path(
    put,
    path = "/api/admin/v1/placement/defrag",
    request_body = PutPlacementDefragRequest,
    params(("If-Match" = Option<String>, Header, description = "Optimistic concurrency resourceVersion")),
    responses(
        (status = 200, description = "Updated placement defrag settings", body = PlacementDefragResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn put_placement_defrag(
    State(state): State<AdminState>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<PutPlacementDefragRequest>,
) -> Result<Json<PlacementDefragResponse>, AdminError> {
    let mut errs = Vec::new();
    let max_moves = match usize::try_from(req.max_moves) {
        Ok(v) => v,
        Err(_) => {
            errs.push("maxMoves must be >= 1".into());
            0
        }
    };
    let min_available = match u32::try_from(req.min_available) {
        Ok(v) => v,
        Err(_) => {
            errs.push("minAvailable must be >= 1".into());
            0
        }
    };
    if !errs.is_empty() {
        return Err(AdminError::validation(errs));
    }
    let cfg = DefragConfig {
        enabled: req.enabled,
        max_moves,
        min_available,
    };
    validate_defrag(&cfg).map_err(AdminError::validation)?;
    let yaml =
        serde_yaml::to_string(&cfg).map_err(|e| AdminError::Unavailable(format!("serialize defrag.yaml: {e}")))?;
    let new_rv = state
        .kube
        .write_placement_cm_key(if_match(&headers), DEFRAG_KEY, yaml)
        .await?;

    emit_audit(
        &state.audit,
        (state.clock)(),
        "put_placement_defrag",
        "ConfigMap",
        &state.kube.placement_specs_cm,
        "ok",
    );

    Ok(Json(PlacementDefragResponse {
        resource_version: Some(new_rv),
        from_configmap: true,
        defrag: PlacementDefragView {
            enabled: cfg.enabled,
            max_moves: cfg.max_moves,
            min_available: cfg.min_available,
        },
    }))
}

#[utoipa::path(
    post,
    path = "/api/admin/v1/models/{name}/move",
    request_body = MoveModelRequest,
    params(
        ("name" = String, Path, description = "NopsyModel metadata.name"),
        ("If-Match" = Option<String>, Header, description = "Optimistic concurrency resourceVersion")
    ),
    responses(
        (status = 200, description = "Placement move request recorded", body = MoveModelResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn request_model_move(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<MoveModelRequest>,
) -> Result<Json<MoveModelResponse>, AdminError> {
    if req.cards.is_empty() || req.cards.iter().any(|c| c.trim().is_empty()) {
        return Err(AdminError::validation(vec![
            "cards must contain at least one non-empty card identifier".into(),
        ]));
    }
    let cards: Vec<String> = req.cards.into_iter().map(|c| c.trim().to_string()).collect();
    let (new_rv, next_rev) = state
        .kube
        .annotate_model_move(&name, if_match(&headers), cards.clone())
        .await?;

    emit_audit(
        &state.audit,
        (state.clock)(),
        "request_model_move",
        "NopsyModel",
        &name,
        "ok",
    );

    Ok(Json(MoveModelResponse {
        name,
        revision: next_rev,
        cards,
        resource_version: Some(new_rv),
    }))
}
