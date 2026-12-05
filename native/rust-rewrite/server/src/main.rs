mod acp_process;
mod provider_probe;
#[cfg(target_os = "linux")]
mod workspace_api;

use std::{
    error::Error,
    io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};

use clap::Parser;
use t3_native_protocol::{Capabilities, EnvironmentDescriptor, Platform};
use t3_native_server::{
    AppState,
    auth::{BrowserAuth, routes as auth_routes},
    load_or_create_identity, router,
};

#[derive(Parser)]
#[command(version, about = "Experimental loopback-only T3 Rust server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:43831", value_parser = parse_loopback)]
    listen: SocketAddr,
    #[arg(long, default_value = ".t3-native-state")]
    state_dir: PathBuf,
    #[arg(long, env = "T3_NATIVE_DESKTOP_READINESS_SECRET", hide = true)]
    readiness_secret: Option<String>,
    /// Enable a synthetic, read-only transcript in a disposable environment.
    #[arg(long)]
    test_thread_fixture: bool,
    /// Allow a signed-in test client to send plain text to the fixed echo fixture.
    #[arg(long, requires = "test_thread_fixture")]
    test_turn_submit: bool,
    /// Allow an authenticated client to save inert ACP drafts in temporary storage.
    #[arg(long, requires = "test_thread_fixture")]
    test_acp_drafts: bool,
    /// Advertise protocol 2 and accept a same-origin read-only browser fixture.
    #[arg(long, requires = "test_thread_fixture", conflicts_with_all = ["test_turn_submit", "test_acp_drafts"])]
    test_web_startup: bool,
    /// Check a trusted absolute Codex executable's App Server handshake, then exit.
    #[arg(long, value_name = "ABSOLUTE_EXECUTABLE", conflicts_with_all = ["test_thread_fixture", "test_turn_submit"])]
    probe_codex_app_server: Option<PathBuf>,
    /// Verify an in-memory synthetic Codex protocol turn, then exit.
    #[arg(long, conflicts_with_all = ["probe_codex_app_server", "test_thread_fixture", "test_turn_submit"])]
    probe_mock_codex_turn: bool,
    /// Verify cancellation of an in-memory synthetic Codex protocol turn, then exit.
    #[arg(long, conflicts_with_all = ["probe_codex_app_server", "probe_mock_codex_turn", "test_thread_fixture", "test_turn_submit"])]
    probe_mock_codex_interrupt: bool,
    /// Initialize a trusted local ACP agent and create a disposable session, then exit.
    #[arg(long, value_name = "ABSOLUTE_EXECUTABLE", conflicts_with_all = ["probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "test_thread_fixture", "test_turn_submit"])]
    probe_acp_agent: Option<PathBuf>,
    /// Start isolated Linux workspace mode with an explicit approved root.
    #[arg(
        long,
        value_name = "ABSOLUTE_DIRECTORY",
        requires = "workspace_file",
        conflicts_with_all = [
            "readiness_secret",
            "test_thread_fixture",
            "test_turn_submit",
            "test_acp_drafts",
            "test_web_startup",
            "probe_codex_app_server",
            "probe_mock_codex_turn",
            "probe_mock_codex_interrupt",
            "probe_acp_agent",
        ]
    )]
    workspace_root: Option<PathBuf>,
    /// Approve one relative source file. Repeat for each allowed file.
    #[arg(long, value_name = "RELATIVE_SOURCE_FILE", requires = "workspace_root")]
    workspace_file: Vec<String>,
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
    if let Some(root) = &args.workspace_root {
        if std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_some() {
            return Err("Workspace mode cannot be combined with browser bootstrap.".into());
        }
        #[cfg(target_os = "linux")]
        {
            workspace_api::serve(args.listen, root, &args.workspace_file, shutdown()).await?;
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            return Err(
                "Approved workspace mode is only available on supported Linux hosts.".into(),
            );
        }
    }
    if let Some(executable) = args.probe_acp_agent {
        acp_process::probe(&executable).await?;
        println!("ACP initialization and session creation passed; no prompt was sent.");
        return Ok(());
    }
    if let Some(executable) = args.probe_codex_app_server {
        provider_probe::probe(&executable).await?;
        println!("Codex App Server handshake passed; no provider turn was started.");
        return Ok(());
    }
    if args.probe_mock_codex_turn {
        let deltas = provider_probe::probe_mock_turn().await?;
        println!(
            "Synthetic Codex protocol turn completed ({deltas} deltas); no executable or provider was used."
        );
        return Ok(());
    }
    if args.probe_mock_codex_interrupt {
        let deltas = provider_probe::probe_mock_interrupt().await?;
        println!(
            "Synthetic Codex protocol turn interrupted ({deltas} delta); no executable or provider was used."
        );
        return Ok(());
    }
    if args.test_acp_drafts && std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_none() {
        return Err("Test ACP drafts require an explicit desktop bootstrap credential.".into());
    }
    if args.test_web_startup && std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_none() {
        return Err("Web startup requires an explicit fixture bootstrap credential.".into());
    }
    let id = load_or_create_identity(&args.state_dir)?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 Rust preview".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: args.test_web_startup.then_some(2),
        },
        readiness_secret: args
            .readiness_secret
            .filter(|key| !key.is_empty())
            .map(Into::into),
    };
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    let credential = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP");
    let credential = match &credential {
        Ok(value) => Some(value.as_str()),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.clone().into()),
    };
    if args.test_turn_submit && credential.is_none() {
        return Err(
            "Test turn submission requires an explicit desktop bootstrap credential.".into(),
        );
    }
    let state_dir = args.state_dir.canonicalize()?;
    let auth = BrowserAuth::new(listener.local_addr()?, id, credential)?.with_server_config(
        state.descriptor.clone(),
        if args.test_web_startup {
            state_dir.clone()
        } else {
            std::env::current_dir()?
        },
        state_dir.clone(),
    );
    let auth = if args.test_thread_fixture {
        auth.with_test_thread_fixture(&state_dir, args.test_turn_submit)?
    } else {
        auth
    };
    let auth = if args.test_acp_drafts {
        auth.with_test_acp_drafts()?
    } else {
        auth
    };
    let auth = if args.test_turn_submit
        && std::env::var_os("T3_NATIVE_TEST_ACP_CHAT").is_some_and(|value| value == "1")
    {
        auth.with_test_acp_chat()?
    } else {
        auth
    };
    let auth = if args.test_web_startup {
        auth.with_test_web_startup()?
    } else {
        auth
    };
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state).merge(auth_routes(auth)))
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
