use std::sync::Arc;
use std::time::Duration;

use nopsy_telemetry::collector::{Collector, CollectorConfig};
use nopsy_telemetry::config::TelemetryConfig;
use nopsy_telemetry::exporter::Exporter;
use nopsy_telemetry::kube_pods::KubePodMeta;
use nopsy_telemetry::podres::{AllocationSource, KubeletPodResources, StaticAllocations};
use nopsy_telemetry::pods::{PodMetaSource, StaticPodMeta};
use nopsy_telemetry::publisher::{SnapshotSink, ValkeySink};
use nopsy_telemetry::rsmd::RsmdSource;
use nopsy_telemetry::vllm::HttpVllmSource;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut args = std::env::args().skip(1);
    let path = match (args.next().as_deref(), args.next()) {
        (Some("--config"), Some(p)) => p,
        _ => "telemetry.yaml".to_string(),
    };
    let cfg: TelemetryConfig = serde_yaml::from_str::<TelemetryConfig>(&std::fs::read_to_string(&path)?)?
        .with_node_name_override(std::env::var("NODE_NAME").ok());

    let (allocs, pods): (Arc<dyn AllocationSource>, Arc<dyn PodMetaSource>) = match &cfg.static_pods {
        Some(sp) => {
            let statics: Arc<dyn AllocationSource> =
                Arc::new(StaticAllocations(sp.iter().map(|p| p.allocation()).collect()));
            let allocs: Arc<dyn AllocationSource> = if std::path::Path::new(&cfg.podresources_socket).exists() {
                Arc::new(KubeletPodResources::connect_uds(
                    &cfg.podresources_socket,
                    &cfg.resource_name,
                )?)
            } else {
                statics
            };
            (allocs, Arc::new(StaticPodMeta(sp.iter().map(|p| p.meta()).collect())))
        }
        None => (
            Arc::new(KubeletPodResources::connect_uds(
                &cfg.podresources_socket,
                &cfg.resource_name,
            )?),
            Arc::new(KubePodMeta::new(kube::Client::try_default().await?, &cfg.node_name)),
        ),
    };

    let mut collector = Collector::new(
        CollectorConfig::new(&cfg.node_name),
        Arc::new(RsmdSource::new(&cfg.rsmd_endpoint)?),
        allocs,
        pods,
        Arc::new(HttpVllmSource::new()),
    );
    let exporter = Arc::new(Exporter::new());
    let l = tokio::net::TcpListener::bind(&cfg.metrics_listen).await?;
    tracing::info!(listen = %cfg.metrics_listen, "metrics listener started");
    tokio::spawn({
        let app = exporter.clone().router();
        async move { axum::serve(l, app).await }
    });
    let mut sink = match &cfg.valkey_url {
        Some(u) => Some(ValkeySink::connect(u).await?),
        None => {
            tracing::warn!("valkey_url not set: snapshots are not published");
            None
        }
    };

    let mut tick = tokio::time::interval(Duration::from_secs(cfg.interval_secs));
    loop {
        tick.tick().await;
        match collector.collect().await {
            Ok(snaps) => {
                exporter.update(&snaps);
                if let Some(s) = sink.as_mut()
                    && let Err(e) = s.publish(&snaps).await
                {
                    tracing::warn!(error = %e, "snapshot publish failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "collect failed"),
        }
    }
}
