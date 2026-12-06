//! Explicit developer demo. Runs canned scenarios only, with a separate
//! disposable SQLite store per scenario and no network or live providers.

use std::{
    ffi::OsStr,
    io::{self, BufRead, Write},
    process::ExitCode,
    time::Duration,
};

use t3_native_protocol::scripted_engine_fixture::{
    SCRIPTED_ENGINE_REPORT_FORMAT, SCRIPTED_ENGINE_REQUEST_MAX_BYTES, ScriptedEngineReport,
    ScriptedEngineRequest,
};

#[path = "../tests/support/scripted_engine.rs"]
mod scripted_engine;
#[path = "../tests/support/scripted_engine_stop.rs"]
mod scripted_engine_stop;

const SCENARIO_TIMEOUT: Duration = Duration::from_secs(30);

fn read_request(input: impl BufRead) -> Result<Option<ScriptedEngineRequest>, ()> {
    let mut frame = Vec::with_capacity(SCRIPTED_ENGINE_REQUEST_MAX_BYTES);
    input
        .take(SCRIPTED_ENGINE_REQUEST_MAX_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .map_err(|_| ())?;
    match frame.pop() {
        None => return Ok(None),
        Some(b'\n') => {}
        _ => return Err(()),
    }
    let request: ScriptedEngineRequest = serde_json::from_slice(&frame).map_err(|_| ())?;
    request.validate().then_some(Some(request)).ok_or(())
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let wire_report = match args.next().as_deref() {
        None => false,
        Some(flag) if flag == OsStr::new("--wire-report") && args.next().is_none() => true,
        Some(flag) if flag == OsStr::new("--request-wire") && args.next().is_none() => {
            match read_request(io::stdin().lock()) {
                Ok(Some(_)) => true,
                Ok(None) => return ExitCode::SUCCESS,
                Err(()) => {
                    eprintln!("Invalid scripted engine request.");
                    return ExitCode::from(2);
                }
            }
        }
        _ => {
            eprintln!(
                "The scripted engine demo accepts only --wire-report, --request-wire, or no arguments."
            );
            return ExitCode::from(2);
        }
    };

    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        eprintln!("Could not start the scripted engine demo runtime.");
        return ExitCode::FAILURE;
    };

    runtime.block_on(async {
        let Ok(completed) = tokio::time::timeout(SCENARIO_TIMEOUT, scripted_engine::run()).await
        else {
            eprintln!("Scripted completion timed out.");
            return ExitCode::FAILURE;
        };
        if !wire_report {
            println!(
                "Scripted completion: {} dispatch events and {} post-dispatch events replayed after SQLite reopen.",
                completed.dispatch_events, completed.replayed_events
            );
        }

        if tokio::time::timeout(SCENARIO_TIMEOUT, scripted_engine_stop::run())
            .await
            .is_err()
        {
            eprintln!("Scripted Stop timed out.");
            return ExitCode::FAILURE;
        }
        if wire_report {
            let report = ScriptedEngineReport {
                format: SCRIPTED_ENGINE_REPORT_FORMAT.into(),
                replayed_events: completed.replayed_events,
                reply: completed.reply,
                stop_persisted: true,
            };
            let line = report
                .validate()
                .then(|| serde_json::to_string(&report).ok())
                .flatten();
            if !line.is_some_and(|line| writeln!(std::io::stdout().lock(), "{line}").is_ok()) {
                eprintln!("Could not emit the scripted engine report.");
                return ExitCode::FAILURE;
            }
        } else {
            println!("Scripted Stop: interruption preserved after SQLite reopen.");
            println!("Generated fixtures only. No live providers or desktop integration.");
        }
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_first_newline_delimited_frame() {
        let mut bytes = serde_json::to_vec(&ScriptedEngineRequest::sample()).unwrap();
        bytes.extend_from_slice(b"\nnot another request\n");
        let mut input = bytes.as_slice();
        assert!(read_request(&mut input).unwrap().is_some());
        assert_eq!(input, b"not another request\n");
        assert!(read_request(&b""[..]).unwrap().is_none());
    }

    #[test]
    fn only_accepts_the_canned_request_and_counts_the_terminator_in_the_cap() {
        let mut bytes = serde_json::to_vec(&ScriptedEngineRequest::sample()).unwrap();
        assert!(read_request(bytes.as_slice()).is_err());
        bytes.resize(SCRIPTED_ENGINE_REQUEST_MAX_BYTES - 1, b' ');
        bytes.push(b'\n');
        assert!(read_request(bytes.as_slice()).unwrap().is_some());
        bytes.insert(0, b' ');
        assert!(read_request(bytes.as_slice()).is_err());
        assert!(read_request(&b"\n"[..]).is_err());
        let mut bad_request = ScriptedEngineRequest::sample();
        bad_request.prompt = "not the sample".into();
        let mut bytes = serde_json::to_vec(&bad_request).unwrap();
        bytes.push(b'\n');
        assert!(read_request(bytes.as_slice()).is_err());
    }
}
