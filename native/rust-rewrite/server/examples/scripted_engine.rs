//! Explicit developer demo. Runs canned scenarios only, with a separate
//! disposable SQLite store per scenario and no network or live providers.

use std::{
    ffi::OsStr,
    io::{self, BufRead, Write},
    process::ExitCode,
    time::Duration,
};

use t3_native_protocol::scripted_engine_fixture::{
    SCRIPTED_ENGINE_REPORT_FORMAT, SCRIPTED_ENGINE_REQUEST_MAX_BYTES,
    SCRIPTED_STOP_FRAME_MAX_BYTES, ScriptedEngineReport, ScriptedEngineRequest, ScriptedStopAction,
    ScriptedStopRequest, ScriptedStopResponse, ScriptedStopStage,
};

#[path = "../tests/support/scripted_engine.rs"]
mod scripted_engine;
#[path = "../tests/support/scripted_engine_active_stop.rs"]
mod scripted_engine_active_stop;
#[path = "../tests/support/scripted_engine_stop.rs"]
mod scripted_engine_stop;

const SCENARIO_TIMEOUT: Duration = Duration::from_secs(30);

fn read_frame<T: serde::de::DeserializeOwned>(
    input: impl BufRead,
    max_frame_bytes: usize,
) -> Result<Option<T>, ()> {
    let mut frame = Vec::with_capacity(max_frame_bytes);
    input
        .take(max_frame_bytes as u64)
        .read_until(b'\n', &mut frame)
        .map_err(|_| ())?;
    match frame.pop() {
        None => return Ok(None),
        Some(b'\n') => {}
        _ => return Err(()),
    }
    serde_json::from_slice(&frame).map(Some).map_err(|_| ())
}

fn read_request(input: impl BufRead) -> Result<Option<ScriptedEngineRequest>, ()> {
    let request: Option<ScriptedEngineRequest> =
        read_frame(input, SCRIPTED_ENGINE_REQUEST_MAX_BYTES)?;
    match request {
        Some(request) if !request.validate() => Err(()),
        _ => Ok(request),
    }
}

fn expect_stop_action(input: impl BufRead, expected: ScriptedStopAction) -> Result<bool, ()> {
    let request: Option<ScriptedStopRequest> = read_frame(input, SCRIPTED_STOP_FRAME_MAX_BYTES)?;
    match request {
        None => Ok(false),
        Some(request) if request.validate() && request.action == expected => Ok(true),
        Some(_) => Err(()),
    }
}

fn invalid_stop_request() -> ExitCode {
    eprintln!("Invalid scripted Stop session request.");
    ExitCode::from(2)
}

fn emit_stop_stage(stage: ScriptedStopStage) -> Result<(), ()> {
    let response = ScriptedStopResponse::new(stage);
    if !response.validate() {
        return Err(());
    }
    let line = serde_json::to_string(&response).map_err(|_| ())?;
    if line.len() >= SCRIPTED_STOP_FRAME_MAX_BYTES {
        return Err(());
    }
    let mut output = io::stdout().lock();
    writeln!(output, "{line}").map_err(|_| ())?;
    output.flush().map_err(|_| ())
}

fn stop_wire_session() -> ExitCode {
    // Hold the same buffered reader and fixture across both requests. The
    // client controls how long to wait between actions; fixture work is timed.
    let mut input = io::stdin().lock();
    match expect_stop_action(&mut input, ScriptedStopAction::Send) {
        Ok(true) => {}
        Ok(false) => return ExitCode::SUCCESS,
        Err(()) => return invalid_stop_request(),
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        eprintln!("Could not start the scripted engine demo runtime.");
        return ExitCode::FAILURE;
    };
    let Ok(fixture) = runtime.block_on(async {
        tokio::time::timeout(SCENARIO_TIMEOUT, scripted_engine::start_fixture(vec![])).await
    }) else {
        eprintln!("Scripted Send timed out.");
        return ExitCode::FAILURE;
    };
    if emit_stop_stage(ScriptedStopStage::Running).is_err() {
        eprintln!("Could not emit the scripted Stop session response.");
        return ExitCode::FAILURE;
    }
    match expect_stop_action(&mut input, ScriptedStopAction::Stop) {
        Ok(true) => {}
        Ok(false) => return ExitCode::SUCCESS,
        Err(()) => return invalid_stop_request(),
    }
    if runtime
        .block_on(async {
            tokio::time::timeout(
                SCENARIO_TIMEOUT,
                scripted_engine_active_stop::settle_started_stop(fixture),
            )
            .await
        })
        .is_err()
    {
        eprintln!("Scripted Stop timed out.");
        return ExitCode::FAILURE;
    }
    if emit_stop_stage(ScriptedStopStage::Interrupted).is_err() {
        eprintln!("Could not emit the scripted Stop session response.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let wire_report = match args.next().as_deref() {
        None => false,
        Some(flag) if flag == OsStr::new("--wire-report") && args.next().is_none() => true,
        Some(flag) if flag == OsStr::new("--stop-session-wire") && args.next().is_none() => {
            return stop_wire_session();
        }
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
                "The scripted engine demo accepts only --wire-report, --request-wire, --stop-session-wire, or no arguments."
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

    fn stop_frame(action: ScriptedStopAction) -> Vec<u8> {
        let mut frame = serde_json::to_vec(&ScriptedStopRequest::new(action)).unwrap();
        frame.push(b'\n');
        frame
    }

    #[test]
    fn stop_reads_one_action_at_a_time_from_the_same_buffer() {
        let mut frames = stop_frame(ScriptedStopAction::Send);
        frames.extend(stop_frame(ScriptedStopAction::Stop));
        let mut input = io::BufReader::new(frames.as_slice());
        assert_eq!(
            expect_stop_action(&mut input, ScriptedStopAction::Send),
            Ok(true)
        );
        assert_eq!(
            expect_stop_action(&mut input, ScriptedStopAction::Stop),
            Ok(true)
        );
        assert_eq!(
            expect_stop_action(&mut input, ScriptedStopAction::Stop),
            Ok(false)
        );
    }

    #[test]
    fn stop_rejects_wrong_actions_partial_frames_and_overlength_frames() {
        let mut send = stop_frame(ScriptedStopAction::Send);
        let stop = stop_frame(ScriptedStopAction::Stop);
        assert_eq!(
            expect_stop_action(stop.as_slice(), ScriptedStopAction::Send),
            Err(())
        );
        assert_eq!(
            expect_stop_action(send.as_slice(), ScriptedStopAction::Stop),
            Err(())
        );
        send.pop();
        assert_eq!(
            expect_stop_action(send.as_slice(), ScriptedStopAction::Send),
            Err(())
        );
        send.resize(SCRIPTED_STOP_FRAME_MAX_BYTES - 1, b' ');
        send.push(b'\n');
        assert_eq!(
            expect_stop_action(send.as_slice(), ScriptedStopAction::Send),
            Ok(true)
        );
        send.insert(0, b' ');
        assert_eq!(
            expect_stop_action(send.as_slice(), ScriptedStopAction::Send),
            Err(())
        );
    }
}
