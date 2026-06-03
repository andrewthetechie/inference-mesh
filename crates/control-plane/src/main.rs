use anyhow::Result;
use clap::Parser;

#[allow(dead_code)]
mod auth;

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
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let args = Args::parse();

    tracing::info!("inference-mesh control-plane starting");

    use sqlx::postgres::PgPoolOptions;

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&args.database_url)
        .await?;
    tracing::info!("connected to postgres");
    let _ = &pool; // migrations added in IM-4b

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
