//! Opt-in Linux loopback developer harness, not the stock client.
//!
//! Supply an independently generated 64-hex bootstrap and a local prebuilt
//! renderer directory. Never run this example against user data.

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{path::PathBuf, process::ExitCode};

    let mut args = std::env::args_os().skip(1);
    let (Some(flag), Some(renderer_dist), None) = (args.next(), args.next(), args.next()) else {
        eprintln!("Usage: phased_renderer_session --renderer-dist /absolute/dist");
        return ExitCode::from(2);
    };
    let renderer_dist = PathBuf::from(renderer_dist);
    if flag != "--renderer-dist" || !renderer_dist.is_absolute() {
        eprintln!("Usage: phased_renderer_session --renderer-dist /absolute/dist");
        return ExitCode::from(2);
    }
    let Ok(bootstrap) = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP") else {
        eprintln!("Set T3_NATIVE_DESKTOP_BOOTSTRAP to 64 random hexadecimal characters.");
        return ExitCode::from(2);
    };
    if t3_native_server::developer_phased_renderer::run(&bootstrap, &renderer_dist)
        .await
        .is_err()
    {
        eprintln!("The phased renderer session did not complete.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The phased renderer session requires Linux.");
    std::process::ExitCode::FAILURE
}
