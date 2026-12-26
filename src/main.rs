use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use berth::config::Config;
use berth::sessions::{Exec, Sessions};
use berth::{mcp, metrics};
use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

/// Claude Code sessions on Kubernetes, one pod per repository.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(long, env = "BERTH_CONFIG", default_value = "/etc/berth/config.yaml")]
    config: PathBuf,
    #[arg(long, env = "BERTH_LISTEN", default_value = "0.0.0.0:8080")]
    listen: String,
    /// `/metrics` on this address, for Prometheus or an OpenTelemetry
    /// collector. There is no token on it. Off when left out.
    #[arg(long, env = "BERTH_METRICS_LISTEN")]
    metrics_listen: Option<SocketAddr>,
    /// Where sessions run. Defaults to the namespace berth itself is in.
    #[arg(long, env = "BERTH_NAMESPACE")]
    namespace: Option<String>,
    /// What MCP clients send as their bearer token.
    #[arg(long, env = "BERTH_TOKEN", hide_env_values = true)]
    token: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,berth=info".into()),
        )
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let args = Args::parse();
    if args.token.is_empty() {
        return Err("BERTH_TOKEN is empty".into());
    }
    let config = Config::parse(&std::fs::read_to_string(&args.config)?);
    // As text: main shows what else it returns the way it looks in the code.
    let config = config.map_err(|err| err.to_string())?;
    let client = kube::Client::try_default().await?;
    let namespace = args
        .namespace
        .unwrap_or_else(|| client.default_namespace().to_owned());
    let inside = Arc::new(Exec::new(client.clone(), &namespace));
    let sessions = Arc::new(Sessions::new(config, client, &namespace, inside)?);

    if let Some(address) = args.metrics_listen {
        let listener = tokio::net::TcpListener::bind(address).await?;
        tokio::spawn(metrics::serve(listener, sessions.clone()));
        tracing::info!(listen = %address, "metrics are up");
    }

    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    tracing::info!(listen = %args.listen, %namespace, "berth is up");
    let mut terminate = signal(SignalKind::terminate())?;
    let server = axum::serve(listener, mcp::routes(sessions.clone(), &args.token))
        .with_graceful_shutdown(async move {
            terminate.recv().await;
        });
    tokio::select! {
        result = server => result?,
        never = sessions.keep_tokens_fresh() => match never {},
        never = sessions.keep_engines() => match never {},
    }
    Ok(())
}
