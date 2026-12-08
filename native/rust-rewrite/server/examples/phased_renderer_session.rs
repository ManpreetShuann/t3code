//! Opt-in Linux loopback developer harness, not the stock client.
//!
//! Supply an independently generated 64-hex bootstrap and a local prebuilt
//! renderer directory. Never run this example against user data.

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{path::PathBuf, process::ExitCode};

    let mut args = std::env::args_os().skip(1);
    const USAGE: &str =
        "Usage: phased_renderer_session --renderer-dist /absolute/dist [--discarded-stop]";
    let (Some(flag), Some(renderer_dist)) = (args.next(), args.next()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let renderer_dist = PathBuf::from(renderer_dist);
    let discarded_stop = match args.next() {
        None => false,
        Some(arg) if arg == "--discarded-stop" && args.next().is_none() => true,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if flag != "--renderer-dist" || !renderer_dist.is_absolute() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let Ok(bootstrap) = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP") else {
        eprintln!("Set T3_NATIVE_DESKTOP_BOOTSTRAP to 64 random hexadecimal characters.");
        return ExitCode::from(2);
    };
    let result = if discarded_stop {
        t3_native_server::developer_phased_renderer::run_discarded_stop(&bootstrap, &renderer_dist)
            .await
    } else {
        t3_native_server::developer_phased_renderer::run(&bootstrap, &renderer_dist).await
    };
    if result.is_err() {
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
