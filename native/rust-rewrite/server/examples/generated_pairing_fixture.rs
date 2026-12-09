//! Isolated, deliberately opt-in loopback pairing and project-read fixture.

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "generated_pairing_fixture/fixture.rs"]
mod fixture;

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    if fixture::run().await.is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("The generated pairing fixture did not start or finish.");
        std::process::ExitCode::FAILURE
    }
}

#[cfg(not(all(target_os = "linux", feature = "private-first-message-fixture")))]
fn main() -> std::process::ExitCode {
    eprintln!("The generated pairing fixture requires Linux and private-first-message-fixture.");
    std::process::ExitCode::FAILURE
}
