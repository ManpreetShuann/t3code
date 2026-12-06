//! Explicit developer demo. Runs canned scenarios only, with a separate
//! disposable SQLite store per scenario and no transport or live providers.

use std::{process::ExitCode, time::Duration};

#[path = "../tests/support/scripted_engine.rs"]
mod scripted_engine;
#[path = "../tests/support/scripted_engine_stop.rs"]
mod scripted_engine_stop;

const SCENARIO_TIMEOUT: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("The scripted engine demo takes no arguments.");
        return ExitCode::from(2);
    }

    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        eprintln!("Could not start the scripted engine demo runtime.");
        return ExitCode::FAILURE;
    };

    runtime.block_on(async {
        let Ok(replayed_events) =
            tokio::time::timeout(SCENARIO_TIMEOUT, scripted_engine::run()).await
        else {
            eprintln!("Scripted completion timed out.");
            return ExitCode::FAILURE;
        };
        println!("Scripted completion: {replayed_events} events replayed after SQLite reopen.");

        if tokio::time::timeout(SCENARIO_TIMEOUT, scripted_engine_stop::run())
            .await
            .is_err()
        {
            eprintln!("Scripted Stop timed out.");
            return ExitCode::FAILURE;
        }
        println!("Scripted Stop: interruption preserved after SQLite reopen.");
        println!("Generated fixtures only. No live providers or desktop integration.");
        ExitCode::SUCCESS
    })
}
