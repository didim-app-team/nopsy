use kube::CustomResourceExt;
use nopsy_operator::crd::NopsyModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("crdgen") => {
            print!("{}", serde_yaml::to_string(&NopsyModel::crd())?);
            println!("---");
            print!(
                "{}",
                serde_yaml::to_string(&nopsy_operator::profile::NopsyProfile::crd())?
            );
        }
        Some("run") => {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .init();
            let client = kube::Client::try_default().await?;
            let addr = std::env::var("NOPSY_OPERATOR_METRICS_ADDR").unwrap_or_else(|_| "0.0.0.0:9090".into());
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!(listen = %addr, "metrics listener started");
            tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, nopsy_operator::metrics::global().router()).await {
                    tracing::error!(error = %e, "metrics server stopped");
                }
            });
            tracing::info!("nopsy-operator started");
            nopsy_operator::controller::run(client).await;
        }
        _ => {
            eprintln!("usage: nopsy-operator <crdgen|run>");
            std::process::exit(2);
        }
    }
    Ok(())
}
