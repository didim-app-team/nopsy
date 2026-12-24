use std::sync::Arc;

use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::config::{GatewayConfig, load_keys};
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::health::{HealthTable, system_clock};
use nopsy_gateway::health_router::HealthAwareEndpointRouter;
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
    let _health_tasks;
    let endpoints: Arc<dyn nopsy_common::EndpointRouter> = if cfg.health_routing {
        let url = cfg.valkey_url.as_deref().ok_or("health_routing requires valkey_url")?;
        let table = Arc::new(HealthTable::new(system_clock()));
        _health_tasks = nopsy_gateway::valkey_sync::spawn(url, table.clone()).await?;
        Arc::new(HealthAwareEndpointRouter::new(table))
    } else {
        Arc::new(StaticEndpointRouter::new(cfg.endpoint_table()))
    };
    let catalog = Arc::new(CatalogRouter::new(vec![]));
    let (models_path, virtual_path) = (
        std::path::PathBuf::from(&cfg.models_file),
        cfg.virtual_models_file.as_ref().map(std::path::PathBuf::from),
    );
    catalog.reload_from(&models_path, virtual_path.as_deref())?;
    let reload_catalog = {
        let (c, m, v) = (catalog.clone(), models_path.clone(), virtual_path.clone());
        move || match c.reload_from(&m, v.as_deref()) {
            Ok(()) => tracing::info!("model catalog reloaded"),
            Err(e) => tracing::warn!(error = %e, "model catalog reload failed; keeping previous table"),
        }
    };
    let _models_watcher = watch_file(&models_path, reload_catalog.clone())?;
    let _virtual_watcher = virtual_path
        .as_ref()
        .map(|p| watch_file(p, reload_catalog))
        .transpose()?;
    let mut guardrail = nopsy_gateway::guardrail::Guardrail::new();
    if let Some(ml) = &cfg.guardrail_ml {
        guardrail = guardrail.with_ml(nopsy_gateway::guardrail::ml_from_settings(ml)?);
        tracing::info!(
            timeout_ms = ml.timeout_ms,
            fail_closed = ml.fail_closed,
            "ML injection classifier enabled"
        );
    }
    let mut state = AppState::new(keys.clone(), catalog, endpoints, Arc::new(guardrail));
    state = state.with_media(nopsy_gateway::media::MediaPolicy::with_hosts(
        cfg.allowed_image_hosts.clone(),
    ));
    if let Some(p) = &cfg.audit_log {
        state = state.with_audit(nopsy_gateway::audit::sink_from_path(p)?);
    }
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
    if let Some(settings) = cfg.cache.clone() {
        let l2: Option<Arc<dyn nopsy_common::CacheStore>> = match &cfg.valkey_url {
            Some(url) => Some(Arc::new(nopsy_gateway::cache::store::ValkeyCache::connect(url).await?)),
            None => None,
        };
        tracing::info!(l2 = l2.is_some(), "exact cache enabled");
        if let Some(sem) = &settings.semantic {
            let blobs = l2
                .clone()
                .ok_or("cache.semantic requires valkey_url (response blobs live in Valkey)")?;
            state = state.with_semantic(nopsy_gateway::cache::semantic::from_config(
                sem,
                blobs,
                nopsy_gateway::quota::system_clock(),
            )?);
            tracing::info!("semantic (L3) cache enabled");
        }
        state = state.with_cache(nopsy_gateway::cache::store::TieredCache::new(settings, l2));
    }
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
