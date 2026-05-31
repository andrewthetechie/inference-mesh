use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "control-plane", about = "inference-mesh control plane")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "control-plane.toml")]
    config: String,

    #[arg(long, env = "IM_BIND", default_value = "0.0.0.0:8080")]
    bind: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let _args = Args::parse();

    tracing::info!("inference-mesh control-plane starting");

    Ok(())
}
