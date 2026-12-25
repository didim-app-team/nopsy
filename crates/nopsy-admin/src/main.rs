use std::sync::Arc;

use nopsy_admin::{
    auth::{TokenVerifier, watch_token_file},
    build_router,
    config::AdminConfig,
    kube_store::KubeStore,
    openapi::openapi_json,
    state::{AdminState, system_clock},
    valkey::RealValkey,
};

fn parse_config_flag(args: &[String]) -> Result<&str, String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--config" {
            return it
                .next()
                .map(String::as_str)
                .ok_or_else(|| "missing value after --config".into());
        }
    }
    Err("usage: nopsy-admin openapi | nopsy-admin [run] --config <admin.yaml>".into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("openapi") {
        println!("{}", openapi_json());
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let cfg_path = parse_config_flag(&args)?;
    let raw = std::fs::read_to_string(cfg_path)?;
    let cfg: AdminConfig = serde_yaml::from_str(&raw)?;

    let auth = Arc::new(TokenVerifier::from_file(&cfg.token_file)?);
    let _watcher = watch_token_file(&cfg.token_file, auth.clone())?;
    let valkey = Arc::new(RealValkey::connect(&cfg.valkey_url).await?);
    let kube_client = kube::Client::try_default().await?;
    let kube = KubeStore::new(
        kube_client,
        cfg.namespace,
        cfg.keys_secret,
        cfg.routing_configmap,
        cfg.catalog_configmap,
        cfg.placement_specs_configmap,
    );

    let scraper = Arc::new(nopsy_admin::monitoring::KubePodScraper::new(
        kube.clone(),
        cfg.gateway_metrics_urls,
        cfg.telemetry_metrics_urls,
        cfg.operator_metrics_urls,
    ));
    let monitoring = nopsy_admin::monitoring::MonitoringHub::new(
        scraper,
        cfg.scrape_interval_secs,
        cfg.retention_secs,
        cfg.max_circuit_events,
    );
    let clock = system_clock();
    let _bg = nopsy_admin::monitoring::spawn_background(
        monitoring.clone(),
        valkey.clone(),
        clock.clone(),
        std::time::Duration::from_secs(cfg.scrape_interval_secs.max(1)),
    );

    let state = AdminState {
        auth,
        valkey,
        kube,
        monitoring,
        audit: Arc::new(nopsy_admin::audit::StdoutAudit),
        clock,
        static_dir: cfg.static_dir,
        gateway_config_file: cfg.gateway_config_file,
    };

    let listener = tokio::net::TcpListener::bind(&cfg.listen).await?;
    tracing::info!(listen = %cfg.listen, "nopsy-admin listening");
    axum::serve(listener, build_router(state)).await?;
    Ok(())
}
