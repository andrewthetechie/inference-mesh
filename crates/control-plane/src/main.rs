use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::serve;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;

#[allow(dead_code)] // TODO: remove when PRD-003 wires auth into handlers
mod auth;
mod http;
mod netbird;
#[allow(dead_code)] // consumed by handler in IM-14
mod registry;
mod state;
#[cfg(test)]
mod testutil;

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the HTTP server (default when no subcommand given)
    Serve,
    /// Apply database migrations and exit
    Migrate,
}

#[derive(Parser, Debug)]
#[command(name = "control-plane", about = "inference-mesh control plane")]
struct Args {
    #[arg(long, env = "IM_CONFIG", default_value = "control-plane.toml")]
    config: String,

    #[arg(long, env = "IM_BIND", default_value = "0.0.0.0:8080")]
    bind: String,

    #[arg(
        long,
        env = "DATABASE_URL",
        default_value = "postgres://postgres:postgres@localhost:5432/inference_mesh"
    )]
    database_url: String,

    #[arg(long, env = "IM_TOKENS_FILE", default_value = "tokens.toml")]
    tokens_file: String,

    #[arg(long, env = "IM_SERVABLE_TTL_SECS", default_value = "30")]
    servable_ttl_secs: u64,

    #[arg(long, env = "IM_REAPER_INTERVAL_SECS", default_value = "10")]
    reaper_interval_secs: u64,

    #[arg(long, env = "IM_REAPER_GRACE_SECS", default_value = "300")]
    reaper_grace_secs: u64,

    #[arg(long, env = "IM_NETBIRD_API_URL")]
    netbird_api_url: Option<String>,

    #[arg(long, env = "IM_NETBIRD_TOKEN")]
    netbird_token: Option<String>,

    #[arg(long, env = "IM_NETBIRD_GROUP")]
    netbird_group: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let args = Args::parse();
    let command = args.command.unwrap_or(Commands::Serve);

    tracing::info!("inference-mesh control-plane starting");

    let token_store = auth::TokenStore::from_file(Path::new(&args.tokens_file))
        .with_context(|| format!("loading tokens from '{}'", args.tokens_file))?;

    let count = token_store.len();
    if count == 0 {
        tracing::warn!("loaded 0 contributor tokens; all agent auth will reject");
    }
    tracing::info!("loaded {} contributor tokens", count);

    let token_store = Arc::new(token_store);

    use sqlx::postgres::PgPoolOptions;

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&args.database_url)
        .await?;
    tracing::info!("connected to postgres");

    sqlx::migrate!("./migrations").run(&pool).await?;
    tracing::info!("migrations applied");

    match command {
        Commands::Migrate => {
            tracing::info!("migrate complete, exiting");
        }
        Commands::Serve => {
            let reaper_pool = pool.clone();
            let reaper_handle = registry::reaper::spawn_reaper(
                reaper_pool,
                std::time::Duration::from_secs(args.reaper_interval_secs),
                std::time::Duration::from_secs(args.servable_ttl_secs),
                std::time::Duration::from_secs(args.reaper_grace_secs),
            );
            tracing::info!(
                reaper_interval_secs = args.reaper_interval_secs,
                reaper_grace_secs = args.reaper_grace_secs,
                "reaper spawned"
            );

            let broker: Arc<dyn netbird::SetupKeyBroker> = match (
                args.netbird_api_url,
                args.netbird_token,
                args.netbird_group,
            ) {
                (Some(api_url), Some(token), group) => {
                    Arc::new(netbird::NetbirdBroker::new(api_url, token, group))
                }
                _ => {
                    anyhow::bail!(
                        "NetBird config incomplete: --netbird-api-url and --netbird-token are required"
                    );
                }
            };

            let app_state = state::AppState {
                pool,
                token_store,
                servable_ttl_secs: args.servable_ttl_secs,
                broker,
            };
            let app = http::router(app_state);
            let listener = TcpListener::bind(&args.bind).await?;
            tracing::info!("serving on {}", args.bind);

            // If the reaper task panics or is cancelled, log a critical error and shut down
            // the server. The reaper is the only mechanism for hard-deleting stale routes;
            // a silent reaper death would cause expired routes to accumulate indefinitely.
            tokio::select! {
                result = reaper_handle => {
                    match result {
                        Ok(()) => {
                            tracing::error!(event = "reaper.exited", "reaper task exited unexpectedly — stale routes will accumulate");
                        }
                        Err(e) => {
                            tracing::error!(event = "reaper.failed", error = %e, "reaper task panicked — stale routes will accumulate");
                        }
                    }
                    return Err(anyhow::anyhow!("reaper task terminated"));
                }
                result = serve(listener, app) => {
                    result?;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TOKENS_ENV_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn test_default_database_url_parsing() {
        let args = Args::try_parse_from(["control-plane"]).unwrap();
        assert_eq!(
            args.database_url,
            "postgres://postgres:postgres@localhost:5432/inference_mesh"
        );
    }

    #[test]
    fn test_database_url_override() {
        let args = Args::try_parse_from([
            "control-plane",
            "--database-url",
            "postgres://user:pass@host:5432/db",
        ])
        .unwrap();
        assert_eq!(args.database_url, "postgres://user:pass@host:5432/db");
    }

    #[test]
    fn test_default_tokens_file() {
        let _lock = TOKENS_ENV_MUTEX.lock().unwrap();
        let args = Args::try_parse_from(["control-plane"]).unwrap();
        assert_eq!(args.tokens_file, "tokens.toml");
    }

    #[test]
    fn test_tokens_file_override() {
        let args =
            Args::try_parse_from(["control-plane", "--tokens-file", "my-tokens.toml"]).unwrap();
        assert_eq!(args.tokens_file, "my-tokens.toml");
    }

    #[test]
    fn test_tokens_file_env() {
        let _lock = TOKENS_ENV_MUTEX.lock().unwrap();
        let original = std::env::var("IM_TOKENS_FILE").ok();
        std::env::set_var("IM_TOKENS_FILE", "env-tokens.toml");
        let args = Args::try_parse_from(["control-plane"]).unwrap();
        match original {
            Some(val) => std::env::set_var("IM_TOKENS_FILE", val),
            None => std::env::remove_var("IM_TOKENS_FILE"),
        }
        assert_eq!(args.tokens_file, "env-tokens.toml");
    }

    #[test]
    fn test_subcommand_migrate() {
        let args = Args::try_parse_from(["control-plane", "migrate"]).unwrap();
        assert!(matches!(args.command, Some(Commands::Migrate)));
    }

    #[test]
    fn test_subcommand_serve() {
        let args = Args::try_parse_from(["control-plane", "serve"]).unwrap();
        assert!(matches!(args.command, Some(Commands::Serve)));
    }

    #[test]
    fn test_default_subcommand_is_serve() {
        let args = Args::try_parse_from(["control-plane"]).unwrap();
        assert!(args.command.is_none());
        let command = args.command.unwrap_or(Commands::Serve);
        assert!(matches!(command, Commands::Serve));
    }
}
