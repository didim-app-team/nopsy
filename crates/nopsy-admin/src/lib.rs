//! Nopsy 관리 API 및 콘솔 서버(`nopsy-admin`). 설계: `DESIGN.md`.

pub mod audit;
pub mod auth;
pub mod config;
pub mod error;
pub mod keys;
pub mod kube_store;
pub mod models;
pub mod monitoring;
pub mod openapi;
pub mod ops;
pub mod profiles;
pub mod spa;
pub mod state;
pub mod usage;
pub mod valkey;

use axum::{Router, middleware, routing::get};

use crate::state::AdminState;

pub fn build_router(state: AdminState) -> Router {
    let api = Router::new()
        .route("/openapi.json", get(openapi::get_openapi))
        .route("/usage", get(usage::get_usage))
        .route("/keys", get(keys::list_keys).post(keys::create_key))
        .route(
            "/keys/{key_id}",
            get(keys::get_key).patch(keys::patch_key).delete(keys::delete_key),
        )
        .route("/keys/{key_id}/rotate", axum::routing::post(keys::rotate_key))
        .route("/endpoints", get(models::list_endpoints))
        .route("/models", get(models::list_models).post(models::create_model))
        .route(
            "/models/{name}",
            get(models::get_model)
                .put(models::update_model)
                .delete(models::delete_model),
        )
        .route("/models/{name}/move", axum::routing::post(ops::request_model_move))
        .route(
            "/virtual-models",
            get(models::get_virtual_models).put(models::put_virtual_models),
        )
        .route("/config/gateway", get(ops::get_gateway_config))
        .route(
            "/placement/specs",
            get(ops::get_placement_specs).put(ops::put_placement_specs),
        )
        .route(
            "/placement/defrag",
            get(ops::get_placement_defrag).put(ops::put_placement_defrag),
        )
        .route("/monitoring/gateway", get(monitoring::get_gateway_monitoring))
        .route("/monitoring/npu", get(monitoring::get_npu_monitoring))
        .route("/monitoring/placement", get(monitoring::get_placement_monitoring))
        .route("/events/circuit", get(monitoring::stream_circuit_events))
        .route("/profiles", get(profiles::list_profiles).post(profiles::create_profile))
        .route(
            "/profiles/{name}",
            get(profiles::get_profile).delete(profiles::delete_profile),
        )
        .route("/profiles/{name}/warmup", axum::routing::post(profiles::warmup_profile))
        .route(
            "/profiles/{name}/capture",
            axum::routing::post(profiles::capture_profile),
        )
        .route("/profiles/{name}/files", get(profiles::list_profile_files))
        .route("/profiles/{name}/files/{*file}", get(profiles::download_profile_file))
        .layer(middleware::from_fn_with_state(state.auth.clone(), auth::require_bearer))
        .with_state(state.clone());

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .nest("/api/admin/v1", api)
        .fallback(spa::serve_spa)
        .with_state(state.static_dir)
}
