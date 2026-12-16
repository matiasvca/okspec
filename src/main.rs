//! Binary entrypoint for `okspec`.
//!
//! Per `ADR-001`, all `tracing` diagnostics are routed exclusively to `stderr`
//! so `stdout` remains clean (critical for `okspec mcp` JSON-RPC 2.0 over `stdio`).

use anyhow::Result;
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    okspec::cli::run().await?;
    Ok(())
}
