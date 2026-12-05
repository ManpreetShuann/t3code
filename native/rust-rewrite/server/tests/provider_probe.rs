#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use serde_json::json;

fn write_mock(directory: &Path, source: &str) -> std::path::PathBuf {
    let executable = directory.join("mock-codex");
    fs::write(&executable, format!("#!/bin/sh\nset -eu\n{source}")).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

fn native_server() -> Command {
    Command::new(env!("CARGO_BIN_EXE_t3-native-server"))
}

#[test]
fn validates_real_pipes_and_does_not_inherit_live_settings() {
    let test = tempfile::tempdir().unwrap();
    let state_dir = test.path().join("unused-state");
    let initialize = json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name":"T3 Code", "title":"T3 Code", "version":env!("CARGO_PKG_VERSION"),
            },
            "capabilities":{"experimentalApi":true},
        },
    });
    let script = format!(
        r#"
[ "$#" = 1 ] && [ "$1" = app-server ]
[ -z "${{OPENAI_API_KEY+x}}" ]
[ -z "${{T3_NATIVE_DESKTOP_BOOTSTRAP+x}}" ]
[ "$HOME" = "$CODEX_HOME" ]
[ "$XDG_CONFIG_HOME" = "$CODEX_HOME" ]
[ "$PWD" -ef "$CODEX_HOME" ]
[ "$CODEX_INTERNAL_ORIGINATOR_OVERRIDE" = 'T3 Code' ]
IFS= read -r first
[ "$first" = '{initialize}' ]
printf '%s\r\n' '{{"method":"mock/notification"}}'
printf '%s\n' '{{"id":1,"result":{{"codexHome":"/tmp/not-disclosed","platformFamily":"unix","platformOs":"linux","userAgent":"PRIVATE_PROVIDER_METADATA"}}}}'
printf '%s\n' 'PRIVATE_PROVIDER_STDERR' >&2
IFS= read -r second
[ "$second" = '{{"method":"initialized"}}' ]
if IFS= read -r unexpected; then exit 44; fi
"#
    );
    let executable = write_mock(test.path(), &script);
    let output = native_server()
        .args(["--probe-codex-app-server"])
        .arg(executable)
        .args(["--state-dir"])
        .arg(&state_dir)
        .env("OPENAI_API_KEY", "synthetic-not-a-real-key")
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", "synthetic-no-credentials")
        .env("CODEX_HOME", test.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "Codex App Server handshake passed; no provider turn was started."
    );
    assert!(!state_dir.exists(), "probe started normal state handling");
}

#[test]
fn rejects_callbacks_instead_of_responding_to_them() {
    let test = tempfile::tempdir().unwrap();
    let path = write_mock(
        test.path(),
        r#"
IFS= read -r first
printf '%s\n' '{"id":99,"method":"item/commandExecution/requestApproval","params":{"secret":"PRIVATE"}}'
if IFS= read -r unexpected; then exit 44; fi
"#,
    );
    let output = native_server()
        .args(["--probe-codex-app-server"])
        .arg(path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("unsupported callback"), "{stderr}");
    assert!(!stderr.contains("PRIVATE"));
    assert!(!stderr.contains("requestApproval"));
}

#[test]
fn rejects_relative_executable_without_falling_back_to_path() {
    let output = native_server()
        .args(["--probe-codex-app-server", "codex"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("absolute path")
    );
}
