#![cfg(target_os = "linux")]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn stub(dir: &Path, source: &str) -> std::path::PathBuf {
    let executable = dir.join("trusted-mock-acp");
    fs::write(&executable, format!("#!/usr/bin/python3\n{source}")).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

fn native_server() -> Command {
    Command::new(env!("CARGO_BIN_EXE_t3-native-server"))
}

#[test]
fn probes_pipes_and_disposable_state_only() {
    let test = tempfile::tempdir().unwrap();
    let state = test.path().join("original");
    let executable = stub(
        test.path(),
        r#"
import json, os, sys, pathlib
assert len(sys.argv) == 1
assert 'OPENAI_API_KEY' not in os.environ
assert 'AZURE_OPENAI_API_KEY' not in os.environ
assert 'T3_NATIVE_DESKTOP_BOOTSTRAP' not in os.environ
assert 'PATH' not in os.environ
assert os.getcwd() == os.environ['HOME'] == os.environ['XDG_STATE_HOME'] == os.environ['CODEX_HOME']
pathlib.Path(__file__).with_name('scratch-path').write_text(os.getcwd())
def response(request, value):
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':value}), flush=True)
hello=json.loads(sys.stdin.readline())
assert hello['method']=='initialize'
assert hello['params']['protocolVersion']==2
assert hello['params']['capabilities']==hello['params']['clientCapabilities']=={}
sys.stderr.write('PRIVATE_STDERR'+('a'*1024*1024))
sys.stderr.flush()
response(hello,{'protocolVersion':1,'agentInfo':{'name':'PRIVATE_PROVIDER_NAME','version':'1'}})
session=json.loads(sys.stdin.readline())
assert session['method']=='session/new'
assert session['id'] != hello['id']
assert session['params']=={'cwd':os.getcwd(),'mcpServers':[]}
response(session,{'sessionId':'PRIVATE_SESSION_ID'})
assert sys.stdin.read() == ''
"#,
    );
    let result = native_server()
        .arg("--probe-acp-agent")
        .arg(executable)
        .arg("--state-dir")
        .arg(&state)
        .env("OPENAI_API_KEY", "fake-parent-secret")
        .env("AZURE_OPENAI_API_KEY", "fake-parent-secret")
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", "fake-parent-secret")
        .env("CODEX_HOME", &state)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result);
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        "ACP initialization and session creation passed; no prompt was sent."
    );
    assert!(!state.exists());
    let scratch = fs::read_to_string(test.path().join("scratch-path")).unwrap();
    assert!(
        !Path::new(&scratch).exists(),
        "disposable workspace was not removed"
    );
}

#[test]
fn rejects_relative_path_and_redacts_peer_error() {
    let relative = native_server()
        .args(["--probe-acp-agent", "trusted-mock-acp"])
        .output()
        .unwrap();
    assert!(!relative.status.success());
    assert!(
        String::from_utf8(relative.stderr)
            .unwrap()
            .contains("absolute path")
    );

    let test = tempfile::tempdir().unwrap();
    let executable = stub(
        test.path(),
        r#"
import json, sys
request = json.loads(sys.stdin.readline())
print(json.dumps({'jsonrpc':'2.0','id':request['id'],'error':{'code':-1,'message':'PRIVATE_PEER_BODY'}}),flush=True)
"#,
    );
    let result = native_server()
        .arg("--probe-acp-agent")
        .arg(executable)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.contains("InitializationRejected"), "{stderr}");
    assert!(!stderr.contains("PRIVATE_PEER_BODY"));
}

#[test]
fn json_probe_is_explicit_and_reports_only_redacted_startup_evidence() {
    let without_agent = native_server().arg("--probe-acp-json").output().unwrap();
    assert!(!without_agent.status.success());

    let test = tempfile::tempdir().unwrap();
    let executable = stub(
        test.path(),
        r#"
import json, sys
def reply(value):
    request = json.loads(sys.stdin.readline())
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':value}),flush=True)
    return request['method']
assert reply({'protocolVersion':1,'agentInfo':{'name':'PRIVATE_AGENT','version':'5'}}) == 'initialize'
assert reply({'sessionId':'PRIVATE_SESSION'}) == 'session/new'
assert sys.stdin.read() == ''
"#,
    );
    let output = native_server()
        .arg("--probe-acp-agent")
        .arg(executable)
        .arg("--probe-acp-json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("PRIVATE_"));
    let actual: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({
            "generation":"v1",
            "protocolVersion":1,
            "completedStage":"session_new",
            "processExit":"exited_successfully",
            "advertisedSessionCapabilities":{"load":false,"list":false,"resume":false,"close":false}
        })
    );
}
