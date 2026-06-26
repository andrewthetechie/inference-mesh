//! Structured JSON logging to stdout for Controller and Agent binaries.

use tracing_subscriber::{fmt, EnvFilter};

/// Initialize structured JSON logs on stdout.
///
/// Respects `RUST_LOG` when set; otherwise defaults to `info` for the workspace.
pub fn init_structured_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    fmt()
        .json()
        .with_writer(std::io::stdout)
        .with_current_span(false)
        .with_span_list(false)
        .with_target(true)
        .with_env_filter(filter)
        .init();
}
