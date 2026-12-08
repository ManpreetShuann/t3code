//! Operator-visible, passive check before selecting a disposable ACP test host.
//! Never starts a provider, mounts resources, creates a proof, or enables a gate.

use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("Usage: acp_host_preflight");
        return ExitCode::from(2);
    }
    inspect()
}

#[cfg(target_os = "linux")]
fn inspect() -> ExitCode {
    use t3_native_server::acp_linux_host_preflight::{LinuxHostPreflight, inspect_current_host};

    match inspect_current_host() {
        LinuxHostPreflight::CandidateOnly => {
            println!("Linux host is a candidate only; no isolation or launch proof was verified.");
            ExitCode::SUCCESS
        }
        LinuxHostPreflight::Unsupported(blocker) => {
            println!("Linux host does not satisfy passive ACP prerequisites: {blocker:?}.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn inspect() -> ExitCode {
    println!("This ACP supervisor preflight requires Linux.");
    ExitCode::FAILURE
}
