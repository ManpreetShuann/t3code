//! One disposable synthetic launch on an authenticated IPv4 loopback socket.
//! Run with an independently generated bootstrap known to your local client:
//! First save `bootstrap=$(openssl rand -hex 32)` for your client. Then run
//! `T3_NATIVE_DESKTOP_BOOTSTRAP="$bootstrap" cargo run -p t3-native-server --features private-first-message-fixture --example private_first_message`
//! from the native Rust workspace.
//! An optional --client-allocated-root-launch accepts one client ID tuple.
//! The example prints the origin and scoped IDs,
//! not the bootstrap, cookie, ticket, submitted text or private file path.
//! Use the existing browser-session and RPC ticket endpoints, send the root
//! launch over that socket, then send a normal WebSocket Close after Preparing.

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use t3_native_server::developer_first_message_fixture as fixture;

    let mut args = std::env::args_os().skip(1);
    let client_allocated_root_launch = match args.next() {
        None => false,
        Some(flag) if flag == "--client-allocated-root-launch" && args.next().is_none() => true,
        _ => {
            eprintln!("Usage: private_first_message [--client-allocated-root-launch]");
            return ExitCode::from(2);
        }
    };
    let Ok(bootstrap) = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP") else {
        eprintln!("Set T3_NATIVE_DESKTOP_BOOTSTRAP to 64 random hexadecimal characters.");
        return ExitCode::from(2);
    };
    let launch = async {
        if client_allocated_root_launch {
            fixture::run_client_allocated_root_launch(&bootstrap).await
        } else {
            fixture::run(&bootstrap).await
        }
    };
    let result = tokio::select! {
        result = launch => result,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("The private first-message fixture was interrupted.");
            return ExitCode::FAILURE;
        }
    };
    if result.is_err() {
        eprintln!("The private first-message fixture did not complete.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("The private first-message fixture requires Unix.");
    std::process::ExitCode::FAILURE
}
