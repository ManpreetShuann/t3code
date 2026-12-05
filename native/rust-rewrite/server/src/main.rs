use std::{
    error::Error,
    io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};

use clap::Parser;
use t3_native_protocol::{Capabilities, EnvironmentDescriptor, Platform};
use t3_native_server::{AppState, load_or_create_identity, router};

#[derive(Parser)]
#[command(version, about = "Experimental loopback-only T3 Rust server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:43831", value_parser = parse_loopback)]
    listen: SocketAddr,
    #[arg(long, default_value = ".t3-native-state")]
    state_dir: PathBuf,
    #[arg(long, env = "T3_NATIVE_DESKTOP_READINESS_SECRET", hide = true)]
    readiness_secret: Option<String>,
}

fn parse_loopback(input: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = input
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    if matches!(addr.ip(), IpAddr::V4(ip) if ip.is_loopback())
        || matches!(addr.ip(), IpAddr::V6(ip) if ip.is_loopback())
    {
        Ok(addr)
    } else {
        Err("only loopback addresses are supported in this prototype".into())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let id = load_or_create_identity(&args.state_dir)?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 Rust preview".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
        },
        readiness_secret: args
            .readiness_secret
            .filter(|key| !key.is_empty())
            .map(Into::into),
    };
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    async fn interrupt() -> io::Result<()> {
        tokio::signal::ctrl_c().await
    }
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _ = interrupt() => {}, _ = term.recv() => {} }
            return;
        }
    }
    let _ = interrupt().await;
}
