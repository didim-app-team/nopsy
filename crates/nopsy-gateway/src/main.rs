use std::sync::Arc;

use nopsy_common::AllowAllGuardrail;
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::config::{GatewayConfig, load_keys, load_models};
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::keystore::StaticKeyStore;
use nopsy_gateway::quota::ValkeyQuotaLimiter;
use nopsy_gateway::reload::watch_file;
use nopsy_gateway::state::AppState;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut args = std::env::args().skip(1);
    let path = match (args.next().as_deref(), args.next()) {
        (Some("--config"), Some(p)) => p,
        _ => "gateway.yaml".to_string(),
    };
    let cfg: GatewayConfig = serde_yaml::from_str(&std::fs::read_to_string(&path)?)?;
    let keys = Arc::new(StaticKeyStore::new(load_keys(&cfg.keys_file)?));
    let keys_path = std::path::PathBuf::from(&cfg.keys_file);
    let (k, p) = (keys.clone(), keys_path.clone());
    let _keys_watcher = watch_file(&keys_path, move || match k.reload_from(&p) {
        Ok(n) => tracing::info!(keys = n, "keys reloaded"),
        Err(e) => tracing::warn!(error = %e, "keys reload failed; keeping previous table"),
    })?;
    let mut state = AppState::new(
        keys.clone(),
        Arc::new(CatalogRouter::new(load_models(&cfg.models_file)?)),
        Arc::new(StaticEndpointRouter::new(cfg.endpoint_table())),
        Arc::new(AllowAllGuardrail),
    );
    let (k, p) = (keys.clone(), keys_path.clone());
    tokio::spawn(async move {
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).expect("SIGHUP handler");
        while hup.recv().await.is_some() {
            match k.reload_from(&p) {
                Ok(n) => tracing::info!(keys = n, "keys reloaded (SIGHUP)"),
                Err(e) => tracing::warn!(error = %e, "keys reload failed; keeping previous table"),
            }
        }
    });
    if let Some(url) = &cfg.valkey_url {
        state = state.with_quota(Arc::new(ValkeyQuotaLimiter::connect(url).await?));
    } else {
        tracing::warn!("valkey_url not set: quotas are disabled");
    }
    if let Some(addr) = &cfg.metrics_listen {
        let l = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!(listen = %addr, "metrics listener started");
        let app = nopsy_gateway::metrics::metrics_router(state.metrics.clone());
        tokio::spawn(async move { axum::serve(l, app).await });
    }
    if let Some(int) = &cfg.internal_ollama {
        let l = tokio::net::TcpListener::bind(&int.listen).await?;
        tracing::info!(listen = %int.listen, "internal ollama listener started");
        let app = nopsy_gateway::build_internal_ollama_router(state.clone().with_default_key(&int.default_key_id));
        tokio::spawn(async move { axum::serve(l, app).await });
    }
    let listener = tokio::net::TcpListener::bind(&cfg.listen).await?;
    tracing::info!(listen = %cfg.listen, "gateway started");
    axum::serve(listener, nopsy_gateway::build_router(state)).await?;
    Ok(())
}
