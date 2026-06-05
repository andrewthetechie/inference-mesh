use std::time::Duration;

use agent::config::Config;
use agent::control_plane::ControlPlaneClient;
#[cfg(not(feature = "netbird"))]
use agent::mesh::FakeMeshClient;
use agent::run::AgentHandle;
use agent::shutdown::shutdown_signal;
use anyhow::Result;
use clap::Parser;

#[cfg(feature = "netbird")]
use agent::mesh::NetbirdMeshClient;

#[derive(Parser, Debug)]
#[command(name = "agent", about = "inference-mesh worker agent")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "agent.toml")]
    config: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .init();

    let args = Args::parse();

    let config = Config::load(&args.config)?;
    config.validate()?;

    let filter = if let Ok(f) = tracing_subscriber::EnvFilter::try_from_default_env() {
        f
    } else {
        tracing_subscriber::EnvFilter::try_new(&config.log_level)
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init();

    let backends_str = if config.backends.is_empty() {
        "none".to_string()
    } else {
        config
            .backends
            .iter()
            .map(|b| format!("{}:{}", b.name, b.port))
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::info!(
        host = %config.host,
        backends = %backends_str,
        "inference-mesh agent starting"
    );

    #[cfg(feature = "netbird")]
    let mesh: Box<dyn agent::mesh::MeshClient> =
        Box::new(NetbirdMeshClient::new(&config.netbird_management_url, &config.host));

    #[cfg(not(feature = "netbird"))]
    let mesh: Box<dyn agent::mesh::MeshClient> = Box::new(FakeMeshClient::new());

    let cp = ControlPlaneClient::new(&config.control_plane_url, &config.control_plane_token);

    let agent = AgentHandle {
        mesh,
        cp,
        config,
        backoff_callback: None,
        check_interval: Duration::from_secs(30),
        shutdown_rx: None,
    };

    tokio::spawn(async {
        shutdown_signal().await;
        agent::shutdown::trigger_shutdown();
    });

    agent.run().await
}
