use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use metering_proxy::config::Config;
use metering_proxy::mesh::{DummyMeshClient, MeshClient};
use metering_proxy::route_client::ReqwestRouteClient;
use metering_proxy::routetable::{spawn_route_poller, RouteTable};
#[cfg(feature = "netbird")]
use metering_proxy::mesh::NetbirdMeshClient;

#[derive(Parser, Debug)]
#[command(name = "metering-proxy", about = "inference-mesh metering proxy")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "metering-proxy.toml")]
    config: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let config = Config::load(&args.config)?;
    config.validate().map_err(|e| anyhow::anyhow!("{}", e))?;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .init();

    tracing::info!(
        bind = %config.bind,
        device = %config.device_name,
        "inference-mesh metering-proxy starting"
    );

    // Connect to NetBird mesh
    #[cfg(feature = "netbird")]
    let mesh: Box<dyn MeshClient> = Box::new(NetbirdMeshClient::new(
        &config.netbird_management_url,
        &config.device_name,
    ));

    #[cfg(not(feature = "netbird"))]
    let mesh: Box<dyn MeshClient> = Box::new(DummyMeshClient::new());

    mesh.connect(Some(&config.netbird_setup_key)).await.map_err(|e| {
        tracing::error!(error = %e, "failed to connect to NetBird mesh");
        anyhow::anyhow!("mesh connect failed: {}", e)
    })?;

    let mesh_ip = mesh.mesh_ip().map_err(|e| {
        tracing::error!(error = %e, "failed to get mesh IP");
        anyhow::anyhow!("mesh_ip failed: {}", e)
    })?;

    tracing::info!(mesh_ip = %mesh_ip, "connected to NetBird mesh");

    // Route table with background polling
    let route_client = Arc::new(ReqwestRouteClient::new(
        &config.control_plane_url,
        reqwest::Client::new(),
    ));
    let route_table = RouteTable::new(route_client);
    spawn_route_poller(route_table.clone(), config.route_poll_interval_secs);

    // Start axum HTTP server
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    tracing::info!(bind = %config.bind, "HTTP server listening");

    let app = axum::Router::new()
        .fallback(metering_proxy::routing::route_handler)
        .with_state(route_table);

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    mesh.stop().await.ok();

    Ok(())
}

async fn shutdown_signal() {
    let mut sigint =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).expect("bind SIGINT");
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("bind SIGTERM");

    tokio::select! {
        _ = sigint.recv() => {},
        _ = sigterm.recv() => {},
    }
    tracing::info!("shutdown signal received");
}
