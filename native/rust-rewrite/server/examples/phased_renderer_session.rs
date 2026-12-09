//! Opt-in Linux loopback developer harness, not the stock client.
//!
//! Supply an independently generated 64-hex bootstrap and a local prebuilt
//! renderer directory. Never run this example against user data.

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{path::PathBuf, process::ExitCode};

    let mut args = std::env::args_os().skip(1);
    const USAGE: &str = "Usage: phased_renderer_session --renderer-dist /absolute/dist [--discarded-stop | --stock-cookie-upgrade | --stock-generated-text | --stock-browser-composer]";
    let (Some(flag), Some(renderer_dist)) = (args.next(), args.next()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let renderer_dist = PathBuf::from(renderer_dist);
    enum Mode {
        Signed,
        DiscardedStop,
        StockCookieUpgrade,
        StockGeneratedText,
        StockBrowserComposer,
    }
    let mode = match args.next() {
        None => Mode::Signed,
        Some(arg) if arg == "--discarded-stop" && args.next().is_none() => Mode::DiscardedStop,
        Some(arg) if arg == "--stock-cookie-upgrade" && args.next().is_none() => {
            Mode::StockCookieUpgrade
        }
        Some(arg) if arg == "--stock-generated-text" && args.next().is_none() => {
            Mode::StockGeneratedText
        }
        Some(arg) if arg == "--stock-browser-composer" && args.next().is_none() => {
            Mode::StockBrowserComposer
        }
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
    use t3_native_server::developer_phased_renderer as demo;
    let result = match mode {
        Mode::Signed => demo::run(&bootstrap, &renderer_dist).await,
        Mode::DiscardedStop => demo::run_discarded_stop(&bootstrap, &renderer_dist).await,
        Mode::StockCookieUpgrade => {
            demo::run_stock_cookie_upgrade(&bootstrap, &renderer_dist).await
        }
        Mode::StockBrowserComposer => {
            demo::run_stock_browser_composer(&bootstrap, &renderer_dist).await
        }
        Mode::StockGeneratedText => {
            demo::run_stock_generated_text(&bootstrap, &renderer_dist).await
        }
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
