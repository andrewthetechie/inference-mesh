use std::process::ExitCode;
use std::sync::Arc;

use common::init_structured_logging;
use controller::{
    build_controller_http_runtime, open_and_migrate, run_reconciliation, serve_controller_http,
    spawn_periodic_offline_monitor, spawn_periodic_reconciliation, Clock, Config, SystemClock,
};
use tracing::{error, info, warn};

#[tokio::main]
async fn main() -> ExitCode {
    init_structured_logging();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}

async fn run() -> Result<(), ExitCode> {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            error!(error = %err, "failed to load config");
            return Err(ExitCode::FAILURE);
        }
    };

    let conn = match open_and_migrate(&config.sqlite_path) {
        Ok(conn) => conn,
        Err(err) => {
            error!(error = %err, "failed to open database");
            return Err(ExitCode::FAILURE);
        }
    };

    let runtime = match build_controller_http_runtime(config.clone(), conn) {
        Ok(runtime) => runtime,
        Err(err) => {
            error!(error = %err, "failed to build HTTP runtime");
            return Err(ExitCode::FAILURE);
        }
    };

    let db = Arc::clone(&runtime.db);
    let litellm = Arc::clone(&runtime.litellm);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);

    let now = {
        let conn = db.lock().expect("db lock");
        match clock.now(&conn) {
            Ok(now) => now,
            Err(err) => {
                error!(error = %err, "failed to read clock");
                return Err(ExitCode::FAILURE);
            }
        }
    };

    let res = {
        let conn = db.lock().expect("db lock");
        run_reconciliation(&conn, litellm.as_ref(), &now)
    }; match res {
        Ok(outcome) => {
            if outcome.healthy {
                info!(
                    providers_scanned = outcome.providers_scanned,
                    repaired_missing = outcome.repaired_missing,
                    deleted_stale = outcome.deleted_stale,
                    delete_recreated = outcome.delete_recreated,
                    "reconciliation healthy"
                );
            } else {
                warn!(
                    error = outcome.last_error.as_deref().unwrap_or("unknown error"),
                    "reconciliation degraded; new provider registrations are gated"
                );
            }
        }
        Err(err) => {
            warn!(
                error = %err,
                "startup reconciliation failed; continuing with registrations gated until recovery"
            );
        }
    }

    spawn_periodic_reconciliation(config.clone(), Arc::clone(&db), Arc::clone(&litellm));
    spawn_periodic_offline_monitor(
        config.clone(),
        Arc::clone(&db),
        Arc::clone(&litellm),
        Arc::clone(&clock),
    );

    info!(
        public_bind_addr = %config.public_bind_addr,
        mesh_bind_addr = %config.mesh_bind_addr,
        monitor_interval_secs = config.monitor_interval_secs,
        heartbeat_interval_secs = config.heartbeat_interval_secs,
        "starting controller listeners"
    );

    if let Err(err) = serve_controller_http(
        runtime,
        config.public_bind_addr,
        config.mesh_bind_addr,
        shutdown_signal(),
    )
    .await
    {
        error!(error = %err, "HTTP server error");
        return Err(ExitCode::FAILURE);
    }

    info!("shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            res = tokio::signal::ctrl_c() => {
                if let Err(err) = res {
                    error!(error = %err, "failed to listen for SIGINT");
                }
            }
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            error!(error = %err, "failed to listen for SIGINT");
        }
    }
}
