use kube::CustomResourceExt;
use nopsy_operator::crd::NopsyModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("crdgen") => print!("{}", serde_yaml::to_string(&NopsyModel::crd())?),
        Some("run") => {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .init();
            let client = kube::Client::try_default().await?;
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
