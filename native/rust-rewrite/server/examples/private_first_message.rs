//! One disposable synthetic launch on an authenticated IPv4 loopback socket.
//! Run with an independently generated bootstrap known to your local client:
//! First save `bootstrap=$(openssl rand -hex 32)` for your client. Then run
//! `T3_NATIVE_DESKTOP_BOOTSTRAP="$bootstrap" cargo run -p t3-native-server --features private-first-message-fixture --example private_first_message`
//! from the native Rust workspace.
//! No arguments are accepted. The example prints the origin and offered IDs,
//! not the bootstrap, cookie, ticket, submitted text or private file path.
//! Use the existing browser-session and RPC ticket endpoints, send the root
//! launch over that socket, then send a normal WebSocket Close after Preparing.

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use t3_native_server::developer_first_message_fixture::run;

    if std::env::args_os().nth(1).is_some() {
        eprintln!("The private first-message fixture takes no arguments.");
        return ExitCode::from(2);
    }
    let Ok(bootstrap) = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP") else {
        eprintln!("Set T3_NATIVE_DESKTOP_BOOTSTRAP to 64 random hexadecimal characters.");
        return ExitCode::from(2);
    };
    let result = tokio::select! {
        result = run(&bootstrap) => result,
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
