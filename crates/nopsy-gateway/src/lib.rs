//! Nopsy gateway. 설계: `DESIGN.md`.

pub use nopsy_route::affinity;
pub mod audit;
pub use nopsy_cache as cache;
pub use nopsy_route::catalog;
pub mod config;
pub use nopsy_route::endpoints;
pub mod error;
pub mod estimator;
pub use nopsy_guardrail::guardrail;
pub mod handlers;
pub use nopsy_route::health;
pub use nopsy_route::health_router;
pub mod keystore;
pub use nopsy_guardrail::media;
pub mod metrics;
pub mod ollama;
pub mod proxy;
pub mod quota;
pub mod reload;
pub mod state;
pub use nopsy_route::valkey_sync;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};

use crate::state::AppState;

fn ollama_routes() -> Router<AppState> {
    Router::new()
        .route("/api/chat", post(handlers::ollama_chat))
        .route("/api/generate", post(handlers::ollama_generate))
        .route("/api/embed", post(handlers::ollama_embed))
        .route("/api/tags", get(handlers::ollama_tags))
}

/// `internal_ollama_listener`용 라우터. `state.default_key_id`가 있으면 무인증 요청을 그 키로 매핑한다.
pub fn build_internal_ollama_router(state: AppState) -> Router {
    ollama_routes()
        .layer(DefaultBodyLimit::max(state.max_json_body_bytes))
        .with_state(state)
}

pub fn build_router(state: AppState) -> Router {
    let audio = Router::new()
        .route("/v1/audio/transcriptions", post(handlers::audio_transcriptions))
        .layer(DefaultBodyLimit::max(state.max_audio_upload_bytes));
    Router::new()
        .route("/v1/chat/completions", post(handlers::chat))
        .route("/v1/embeddings", post(handlers::embeddings))
        .route("/v1/rerank", post(handlers::rerank))
        .route("/v1/models", get(handlers::models))
        .merge(ollama_routes())
        .layer(DefaultBodyLimit::max(state.max_json_body_bytes))
        .merge(audio)
        .with_state(state)
}
