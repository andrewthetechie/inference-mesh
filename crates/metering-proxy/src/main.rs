use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "metering-proxy", about = "inference-mesh metering proxy")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "metering-proxy.toml")]
    config: String,

    #[arg(long, env = "IM_BIND", default_value = "0.0.0.0:8081")]
    bind: String,

    #[arg(
        long,
        env = "IM_CONTROL_PLANE_URL",
        default_value = "http://localhost:8080"
    )]
    control_plane_url: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let _args = Args::parse();

    tracing::info!("inference-mesh metering-proxy starting");

    Ok(())
}
