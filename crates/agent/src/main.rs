use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "agent", about = "inference-mesh worker agent")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "agent.toml")]
    config: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let _args = Args::parse();

    tracing::info!("inference-mesh agent starting");

    Ok(())
}
