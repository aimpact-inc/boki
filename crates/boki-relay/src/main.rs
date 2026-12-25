//! Standalone CLI entry point for the self-hostable `boki-relay` server.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use boki_relay::{DEFAULT_RELAY_BIND, RelayServer, WebhookWakeAdapter};

#[tokio::main]
async fn main() -> ExitCode {
    let bind_raw = match parse_bind_arg(
        std::env::args().skip(1),
        std::env::var("BOKI_RELAY_BIND").ok(),
    ) {
        Ok(Some(addr)) => addr,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    let bind_addr: SocketAddr = match bind_raw.parse() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("invalid bind address '{bind_raw}': {err}");
            return ExitCode::FAILURE;
        }
    };

    let wake = Arc::new(WebhookWakeAdapter::new(false, Duration::from_secs(5)));
    let server = match RelayServer::bind_with_wake(bind_addr, wake).await {
        Ok(server) => server,
        Err(err) => {
            eprintln!("failed to bind boki-relay on {bind_addr}: {err}");
            return ExitCode::FAILURE;
        }
    };

    eprintln!("boki-relay listening on {}", server.local_addr());
    let shutdown = server.shutdown_handle();
    if tokio::signal::ctrl_c().await.is_ok() {
        shutdown.shutdown();
    }
    server.wait().await;
    ExitCode::SUCCESS
}

fn parse_bind_arg(
    args: impl IntoIterator<Item = String>,
    env_bind: Option<String>,
) -> Result<Option<String>, String> {
    let mut iter = args.into_iter();
    let mut cli_bind: Option<String> = None;

    while let Some(arg) = iter.next() {
        if arg == "--help" || arg == "-h" {
            println!(
                "boki-relay\n\n\
                 USAGE:\n  boki-relay [--bind <ADDR>]\n\n\
                 ENV:\n  BOKI_RELAY_BIND  TCP bind address (default: {DEFAULT_RELAY_BIND})"
            );
            return Ok(None);
        } else if arg == "--bind" {
            let value = iter
                .next()
                .ok_or_else(|| "missing value for --bind".to_owned())?;
            cli_bind = Some(value);
        } else if let Some(value) = arg.strip_prefix("--bind=") {
            if value.is_empty() {
                return Err("missing value for --bind=".to_owned());
            }
            cli_bind = Some(value.to_owned());
        } else {
            return Err(format!("unknown argument: {arg}"));
        }
    }

    Ok(Some(
        cli_bind
            .or(env_bind)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELAY_BIND.to_owned()),
    ))
}
