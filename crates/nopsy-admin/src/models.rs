//! 엔드포인트·모델·가상 모델 조회(Step 8.1) 및 편집(Step 8.3).

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use kube::ResourceExt;
use nopsy_common::{ModelSpec, NpuEndpointHealthSnapshot, RoutingState, VirtualModel, validate_catalog};
use nopsy_operator::{
    crd::{NopsyModel, NopsyModelSpec, NopsyModelStatus},
    placement::{provisional_spec, validate_auto},
    validate::validate as validate_operator_spec,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    audit::emit_audit,
    error::{AdminError, AdminJson},
    keys::if_match_header,
    state::AdminState,
};

pub const STALE_DEGRADED_MS: u64 = 15_000;
pub const STALE_OPEN_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EndpointsResponse {
    #[schema(value_type = Vec<crate::openapi::EndpointSnapshotSchema>)]
    pub endpoints: Vec<NpuEndpointHealthSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NopsyModelItem {
    pub name: String,
    pub namespace: String,
    pub resource_version: Option<String>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[schema(value_type = crate::openapi::NopsyModelSpecSchema)]
    pub spec: NopsyModelSpec,
    #[schema(value_type = Option<crate::openapi::NopsyModelStatusSchema>)]
    pub status: Option<NopsyModelStatus>,
    pub in_catalog: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ModelsListResponse {
    pub models: Vec<NopsyModelItem>,
    #[schema(value_type = Vec<crate::openapi::CatalogModelSchema>)]
    pub catalog: Vec<ModelSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VirtualModelsResponse {
    pub resource_version: Option<String>,
    #[schema(value_type = Vec<crate::openapi::VirtualModelSchema>)]
    pub virtual_models: Vec<VirtualModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PutVirtualModelsRequest {
    #[schema(value_type = Vec<crate::openapi::VirtualModelSchema>)]
    pub virtual_models: Vec<VirtualModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CreateModelRequest {
    pub name: String,
    #[schema(value_type = crate::openapi::NopsyModelSpecSchema)]
    pub spec: NopsyModelSpec,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UpdateModelRequest {
    #[schema(value_type = crate::openapi::NopsyModelSpecSchema)]
    pub spec: NopsyModelSpec,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConfirmRequest {
    #[serde(default)]
    pub confirm: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ModelDetailResponse {
    pub model: NopsyModelItem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ModelDeletedResponse {
    pub deleted: String,
}

pub fn apply_staleness(mut snap: NpuEndpointHealthSnapshot, now_ms: u64) -> NpuEndpointHealthSnapshot {
    let age = now_ms.saturating_sub(snap.updated_at_unix_ms);
    let effective = if age > STALE_OPEN_MS {
        RoutingState::CircuitOpen
    } else if age > STALE_DEGRADED_MS && snap.routing_state == RoutingState::Healthy {
        RoutingState::Degraded
    } else {
        snap.routing_state
    };
    snap.routing_state = effective;
    snap.weight_multiplier = effective.weight_multiplier();
    snap
}

pub fn to_model_item(m: NopsyModel, catalog: &[ModelSpec], default_ns: &str) -> NopsyModelItem {
    let name = m.name_any();
    let namespace = m.namespace().unwrap_or_else(|| default_ns.to_string());
    let resource_version = m.metadata.resource_version.clone();
    let annotations = m.metadata.annotations.unwrap_or_default();
    let in_catalog = catalog.iter().any(|c| c.name == m.spec.served_model_name);
    NopsyModelItem {
        name,
        namespace,
        resource_version,
        annotations,
        spec: m.spec,
        status: m.status,
        in_catalog,
    }
}

fn valid_dns_label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn validate_nopsy_model(name: &str, spec: &NopsyModelSpec, confirm: Option<&str>) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    if !valid_dns_label(name) {
        errs.push(format!(
            "metadata.name `{name}` must be a lowercase DNS-1123 label (<= 63 chars)"
        ));
    }
    if spec.is_auto() {
        errs.extend(validate_auto(spec));
        if let Err(e) = validate_operator_spec(&provisional_spec(spec)) {
            errs.extend(e);
        }
    } else if let Err(e) = validate_operator_spec(spec) {
        errs.extend(e);
    }
    let scales_to_zero = if let Some(d) = &spec.disaggregation {
        d.prefill.replicas == 0 || d.decode.replicas == 0
    } else {
        spec.replicas == 0
    };
    if scales_to_zero && confirm != Some(name) {
        errs.push(format!("setting replicas to 0 requires confirm == `{name}`"));
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/endpoints",
    responses((status = 200, description = "NPU endpoint snapshots", body = EndpointsResponse))
)]
pub async fn list_endpoints(State(state): State<AdminState>) -> Result<Json<EndpointsResponse>, AdminError> {
    let now_ms = (state.clock)();
    let mut endpoints: Vec<NpuEndpointHealthSnapshot> = state
        .valkey
        .endpoint_snapshots()
        .await
        .map_err(AdminError::Unavailable)?
        .into_iter()
        .map(|s| apply_staleness(s, now_ms))
        .collect();
    endpoints.sort_by(|a, b| a.endpoint_id.cmp(&b.endpoint_id));
    Ok(Json(EndpointsResponse { endpoints }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/models",
    responses((status = 200, description = "NopsyModel CRs and catalog", body = ModelsListResponse))
)]
pub async fn list_models(State(state): State<AdminState>) -> Result<Json<ModelsListResponse>, AdminError> {
    let crs = state.kube.list_models().await?;
    let catalog = state.kube.read_catalog().await?;
    let mut models: Vec<NopsyModelItem> = crs
        .into_iter()
        .map(|m| to_model_item(m, &catalog, &state.kube.namespace))
        .collect();
    models.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(ModelsListResponse { models, catalog }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/virtual-models",
    responses((status = 200, description = "Virtual models configuration", body = VirtualModelsResponse))
)]
pub async fn get_virtual_models(State(state): State<AdminState>) -> Result<Json<VirtualModelsResponse>, AdminError> {
    let (resource_version, virtual_models) = state.kube.read_virtual_models().await?;
    Ok(Json(VirtualModelsResponse {
        resource_version,
        virtual_models,
    }))
}

#[utoipa::path(
    put,
    path = "/api/admin/v1/virtual-models",
    request_body = PutVirtualModelsRequest,
    responses(
        (status = 200, description = "Virtual models updated", body = VirtualModelsResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn put_virtual_models(
    State(state): State<AdminState>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<PutVirtualModelsRequest>,
) -> Result<Json<VirtualModelsResponse>, AdminError> {
    let catalog = state.kube.read_catalog().await?;
    validate_catalog(&catalog, &req.virtual_models).map_err(|e| AdminError::validation(vec![e]))?;

    let rv = state
        .kube
        .write_virtual_models(if_match_header(&headers), &req.virtual_models)
        .await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "put_virtual_models",
        "ConfigMap",
        &state.kube.routing_cm,
        "ok",
    );
    Ok(Json(VirtualModelsResponse {
        resource_version: Some(rv),
        virtual_models: req.virtual_models,
    }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/models/{name}",
    params(("name" = String, Path, description = "NopsyModel metadata.name")),
    responses(
        (status = 200, description = "NopsyModel detail", body = ModelDetailResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn get_model(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<ModelDetailResponse>, AdminError> {
    let m = state.kube.get_model(&name).await?;
    let catalog = state.kube.read_catalog().await?;
    Ok(Json(ModelDetailResponse {
        model: to_model_item(m, &catalog, &state.kube.namespace),
    }))
}

#[utoipa::path(
    post,
    path = "/api/admin/v1/models",
    request_body = CreateModelRequest,
    responses(
        (status = 201, description = "NopsyModel created", body = ModelDetailResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 409, description = "Already exists", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn create_model(
    State(state): State<AdminState>,
    AdminJson(req): AdminJson<CreateModelRequest>,
) -> Result<(StatusCode, Json<ModelDetailResponse>), AdminError> {
    validate_nopsy_model(&req.name, &req.spec, req.confirm.as_deref()).map_err(AdminError::validation)?;
    let mut cr = NopsyModel::new(&req.name, req.spec);
    cr.metadata.namespace = Some(state.kube.namespace.clone());
    let created = state.kube.create_model(&cr).await?;
    emit_audit(
        &state.audit,
        (state.clock)(),
        "create_model",
        "NopsyModel",
        &req.name,
        "ok",
    );
    let catalog = state.kube.read_catalog().await?;
    Ok((
        StatusCode::CREATED,
        Json(ModelDetailResponse {
            model: to_model_item(created, &catalog, &state.kube.namespace),
        }),
    ))
}

#[utoipa::path(
    put,
    path = "/api/admin/v1/models/{name}",
    params(("name" = String, Path, description = "NopsyModel metadata.name")),
    request_body = UpdateModelRequest,
    responses(
        (status = 200, description = "NopsyModel updated", body = ModelDetailResponse),
        (status = 400, description = "Validation failed", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn update_model(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<UpdateModelRequest>,
) -> Result<Json<ModelDetailResponse>, AdminError> {
    validate_nopsy_model(&name, &req.spec, req.confirm.as_deref()).map_err(AdminError::validation)?;
    let mut cr = NopsyModel::new(&name, req.spec);
    cr.metadata.namespace = Some(state.kube.namespace.clone());
    let updated = state.kube.replace_model(&name, if_match_header(&headers), cr).await?;
    emit_audit(&state.audit, (state.clock)(), "update_model", "NopsyModel", &name, "ok");
    let catalog = state.kube.read_catalog().await?;
    Ok(Json(ModelDetailResponse {
        model: to_model_item(updated, &catalog, &state.kube.namespace),
    }))
}

#[utoipa::path(
    delete,
    path = "/api/admin/v1/models/{name}",
    params(("name" = String, Path, description = "NopsyModel metadata.name")),
    request_body = ConfirmRequest,
    responses(
        (status = 200, description = "NopsyModel deleted", body = ModelDeletedResponse),
        (status = 400, description = "Missing confirmation", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Not found", body = crate::error::ErrorEnvelope),
        (status = 409, description = "ResourceVersion conflict", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn delete_model(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    AdminJson(req): AdminJson<ConfirmRequest>,
) -> Result<Json<ModelDeletedResponse>, AdminError> {
    if req.confirm != name {
        return Err(AdminError::validation(vec![format!(
            "deleting `{name}` requires confirm == `{name}`"
        )]));
    }
    state.kube.delete_model(&name, if_match_header(&headers)).await?;
    emit_audit(&state.audit, (state.clock)(), "delete_model", "NopsyModel", &name, "ok");
    Ok(Json(ModelDeletedResponse { deleted: name }))
}
