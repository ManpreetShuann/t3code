//! `shell.openInEditor`, after the original `externalLauncher.launchEditor`.
//!
//! Everything that touches the host's programs goes through [`EditorHost`], so
//! tests drive the launcher with a fake and never start an editor.

use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

use regex::Regex;
use serde_json::{Value, json};

use super::fs_ops::blocking;
use super::paths::{Access, display, normalize};
use super::wire::{LaunchEditorInput, Position};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaunchStyle {
    DirectPath,
    Goto,
    LineColumn,
}

pub struct EditorDef {
    pub id: &'static str,
    pub commands: Option<&'static [&'static str]>,
    pub base_args: &'static [&'static str],
    pub launch_style: LaunchStyle,
}

const fn editor(
    id: &'static str,
    commands: &'static [&'static str],
    base_args: &'static [&'static str],
    launch_style: LaunchStyle,
) -> EditorDef {
    EditorDef {
        id,
        commands: Some(commands),
        base_args,
        launch_style,
    }
}

const fn jetbrains(id: &'static str, commands: &'static [&'static str]) -> EditorDef {
    editor(id, commands, &[], LaunchStyle::LineColumn)
}

/// The original `EDITORS` table, in order.
pub static EDITORS: [EditorDef; 22] = [
    editor("cursor", &["cursor"], &["--classic"], LaunchStyle::Goto),
    editor("trae", &["trae"], &[], LaunchStyle::Goto),
    editor("kiro", &["kiro"], &["ide"], LaunchStyle::Goto),
    editor("vscode", &["code"], &[], LaunchStyle::Goto),
    editor(
        "vscode-insiders",
        &["code-insiders"],
        &[],
        LaunchStyle::Goto,
    ),
    editor("vscodium", &["codium"], &[], LaunchStyle::Goto),
    editor("zed", &["zed", "zeditor"], &[], LaunchStyle::DirectPath),
    editor(
        "antigravity",
        &["antigravity-ide", "agy-ide"],
        &[],
        LaunchStyle::Goto,
    ),
    jetbrains("idea", &["idea"]),
    jetbrains("aqua", &["aqua"]),
    jetbrains("clion", &["clion"]),
    jetbrains("datagrip", &["datagrip"]),
    jetbrains("dataspell", &["dataspell"]),
    jetbrains("goland", &["goland"]),
    jetbrains("phpstorm", &["phpstorm"]),
    jetbrains("pycharm", &["pycharm"]),
    jetbrains("rider", &["rider"]),
    jetbrains("rubymine", &["rubymine"]),
    jetbrains("rustrover", &["rustrover"]),
    jetbrains("webstorm", &["webstorm"]),
    EditorDef {
        id: "file-manager",
        commands: None,
        base_args: &[],
        launch_style: LaunchStyle::DirectPath,
    },
    editor("devin", &["devin-desktop"], &[], LaunchStyle::Goto),
];

/// The host programs the launcher reaches.
pub trait EditorHost: Send + Sync {
    /// `"linux"`, `"darwin"` or `"win32"`.
    fn platform(&self) -> &'static str;
    fn env_var(&self, key: &str) -> Option<String>;
    /// Whether `command` resolves on `PATH`.
    fn has_command(&self, command: &str) -> bool;
    /// Starts `command` detached with its output ignored.
    fn spawn_detached(&self, command: &str, args: &[String]) -> Result<(), String>;
    /// Runs `command` to its end, or `None` when it cannot start or outlives `timeout`.
    fn run(&self, command: &str, args: &[String], timeout: Duration) -> Option<(i32, String)>;
}

/// The real host: `PATH` lookup and detached spawns.
pub struct SystemEditorHost;

impl EditorHost for SystemEditorHost {
    fn platform(&self) -> &'static str {
        match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            _ => "linux",
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    fn has_command(&self, command: &str) -> bool {
        if command.contains('/') {
            return is_executable(Path::new(command));
        }
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path)
                .filter(|dir| !dir.as_os_str().is_empty())
                .any(|dir| is_executable(&dir.join(command)))
        })
    }

    fn spawn_detached(&self, command: &str, args: &[String]) -> Result<(), String> {
        let mut process = Command::new(command);
        process
            .args(args)
            // Inherited, this would make Electron editors run as Node and exit.
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            process.process_group(0);
        }
        let mut child = process.spawn().map_err(|error| error.to_string())?;
        // Reap it in the background so it never lingers as a zombie.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn run(&self, command: &str, args: &[String], timeout: Duration) -> Option<(i32, String)> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut stdout = String::new();
                    if let Some(mut pipe) = child.stdout.take() {
                        let _ = pipe.read_to_string(&mut stdout);
                    }
                    return Some((status.code().unwrap_or(-1), stdout));
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    // Only the child this call started is stopped.
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

static TARGET_WITH_POSITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?s)(.*?):(\d+)(?::(\d+))?$").expect("valid regex"));
static NUMERIC_SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":\d+(?::|$)").expect("valid regex"));

/// `!Number.isNaN(Number(segment))`.
fn js_numeric(segment: &str) -> bool {
    let trimmed = segment.trim();
    if trimmed.is_empty() || matches!(trimmed, "Infinity" | "+Infinity" | "-Infinity") {
        return true;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = trimmed.strip_prefix(prefix) {
            return !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
        }
    }
    trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
        && trimmed.parse::<f64>().is_ok()
}

struct Positioned {
    path: String,
    line: String,
    column: Option<String>,
}

/// `resolveCommandEditorArgs`.
pub fn command_args(
    style: LaunchStyle,
    target: &str,
    is_directory: bool,
    project_root: Option<&str>,
    position: Option<Position>,
) -> Vec<String> {
    let parsed = match position {
        None => TARGET_WITH_POSITION.captures(target).and_then(|captures| {
            let path = captures.get(1)?.as_str();
            (!path.is_empty()).then(|| Positioned {
                path: path.to_owned(),
                line: captures[2].to_owned(),
                column: captures.get(3).map(|m| m.as_str().to_owned()),
            })
        }),
        Some(position) => position.line.map(|line| Positioned {
            path: target.to_owned(),
            line: line.to_string(),
            column: position.column.map(|column| column.to_string()),
        }),
    };
    let positioned = parsed.as_ref().map_or_else(
        || target.to_owned(),
        |p| {
            let mut joined = format!("{}:{}", p.path, p.line);
            if let Some(column) = &p.column {
                joined.push(':');
                joined.push_str(column);
            }
            joined
        },
    );
    match style {
        LaunchStyle::DirectPath => vec![positioned],
        LaunchStyle::Goto => {
            // An existing folder wins over a position: `build:2026` is a legal folder name.
            if is_directory {
                return vec!["--new-window".into(), target.into()];
            }
            // VS Code splits every numeric colon segment, including ones inside the filename.
            if position.is_some() && target.split(':').any(js_numeric) {
                return vec![target.into()];
            }
            match parsed {
                Some(_) => vec!["--goto".into(), positioned],
                None => vec![target.into()],
            }
        }
        LaunchStyle::LineColumn => match parsed {
            None => vec![target.into()],
            Some(p) => {
                let mut args: Vec<String> = project_root.map(str::to_owned).into_iter().collect();
                args.push("--line".into());
                args.push(p.line);
                if let Some(column) = p.column {
                    // JetBrains IDEs count `--column` from 0; targets count from 1.
                    let column = column.parse::<u64>().unwrap_or(1).saturating_sub(1);
                    args.push("--column".into());
                    args.push(column.to_string());
                }
                args.push(p.path);
                args
            }
        },
    }
}

fn spawn_error(editor: &str, target: &str, command: &str, args: &[String], cause: String) -> Value {
    json!({
        "_tag": "ExternalLauncherEditorSpawnError",
        "editor": editor,
        "target": target,
        "command": command,
        "args": args,
        "cause": { "name": "Error", "message": cause },
    })
}

fn has_graphical_session(host: &dyn EditorHost) -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|key| {
        host.env_var(key)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// xdg-open needs an `inode/directory` handler, or detached launches fail silently.
fn file_manager_command(host: &dyn EditorHost) -> Option<&'static str> {
    match host.platform() {
        "darwin" => Some("open"),
        "win32" => None,
        _ => {
            let usable = has_graphical_session(host)
                && host.has_command("xdg-open")
                && host.has_command("xdg-mime")
                && host
                    .run(
                        "xdg-mime",
                        &["query".into(), "default".into(), "inode/directory".into()],
                        PROBE_TIMEOUT,
                    )
                    .is_some_and(|(code, stdout)| code == 0 && !stdout.trim().is_empty());
            usable.then_some("xdg-open")
        }
    }
}

fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

struct Launch {
    command: String,
    args: Vec<String>,
    wait_for_exit: bool,
}

pub async fn launch(
    host: &dyn EditorHost,
    access: &Access,
    input: LaunchEditorInput,
) -> Result<(), Value> {
    let editor = input.editor;
    // Clients send `~/` host paths as written; launches run without a shell to expand them.
    let target = display(&access.expand_home(&input.cwd));
    let project_root = input
        .project_root
        .as_deref()
        .map(|root| display(&access.expand_home(root)));
    let resolved = access.resolve(&target);
    let missing = || {
        json!({
            "_tag": "ExternalLauncherRevealTargetMissingError",
            "editor": editor.id,
            "target": target,
        })
    };
    // This port opens only what it serves; elsewhere reads as nothing there.
    let inside = {
        let (access, resolved) = (access.clone(), resolved.clone());
        blocking(move || {
            access.allows(&resolved)
                && std::fs::canonicalize(&resolved).map_or(true, |real| access.allows(&real))
        })
        .await
    };
    if !inside {
        return Err(missing());
    }

    let mut position = input.position;
    if editor.id == "zed"
        && let Some(line) = position.and_then(|p| p.line)
    {
        // Zed resolves existing paths before positions, so ambiguous spellings stay literal.
        let column = position.and_then(|p| p.column);
        let spelled = match column {
            Some(column) => format!("{target}:{line}:{column}"),
            None => format!("{target}:{line}"),
        };
        let spelled = normalize(&access.resolve(&spelled));
        let collision = NUMERIC_SEGMENT.is_match(&target)
            || (access.allows(&spelled) && spelled.symlink_metadata().is_ok());
        if collision {
            position = Some(Position::default());
        }
    }

    let launch = if let Some(commands) = editor.commands {
        // On Linux OpenZFS installs a `zed` daemon, so Zed's own name goes first.
        let ordered: Vec<&str> = if editor.id == "zed" && host.platform() == "linux" {
            commands.iter().rev().copied().collect()
        } else {
            commands.to_vec()
        };
        let Some(command) = ordered
            .into_iter()
            .find(|command| host.has_command(command))
        else {
            return Err(json!({
                "_tag": "ExternalLauncherCommandNotFoundError",
                "editor": editor.id,
                "command": commands[0],
            }));
        };
        let is_directory = editor.launch_style == LaunchStyle::Goto && resolved.is_dir();
        let mut args: Vec<String> = editor
            .base_args
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        args.extend(command_args(
            editor.launch_style,
            &target,
            is_directory,
            project_root.as_deref(),
            position,
        ));
        Launch {
            command: command.to_owned(),
            args,
            wait_for_exit: false,
        }
    } else {
        let unsupported =
            json!({ "_tag": "ExternalLauncherUnsupportedEditorError", "editor": editor.id });
        let Some(command) = file_manager_command(host) else {
            return Err(unsupported);
        };
        if input.reveal {
            // Explorer answers /select of a missing path by opening its default folder.
            if resolved.symlink_metadata().is_err() {
                return Err(missing());
            }
            if command == "open" {
                Launch {
                    command: "open".into(),
                    args: vec!["-R".into(), target.clone()],
                    wait_for_exit: true,
                }
            } else {
                let shown = host.has_command("gdbus")
                    && host
                        .run(
                            "gdbus",
                            &[
                                "call".into(),
                                "--session".into(),
                                "--dest".into(),
                                "org.freedesktop.FileManager1".into(),
                                "--object-path".into(),
                                "/org/freedesktop/FileManager1".into(),
                                "--method".into(),
                                "org.freedesktop.FileManager1.ShowItems".into(),
                                format!("[\"{}\"]", file_url(&display(&resolved))),
                                String::new(),
                            ],
                            PROBE_TIMEOUT,
                        )
                        .is_some_and(|(code, _)| code == 0);
                if shown {
                    return Ok(());
                }
                let parent = Path::new(&target)
                    .parent()
                    .map_or_else(|| target.clone(), display);
                Launch {
                    command: command.into(),
                    args: vec![parent],
                    wait_for_exit: false,
                }
            }
        } else {
            Launch {
                command: command.into(),
                args: vec![target.clone()],
                wait_for_exit: false,
            }
        }
    };

    if !host.has_command(&launch.command) {
        return Err(json!({
            "_tag": "ExternalLauncherCommandNotFoundError",
            "editor": editor.id,
            "command": launch.command,
        }));
    }
    if launch.wait_for_exit {
        return match host.run(&launch.command, &launch.args, Duration::from_secs(30)) {
            Some((0, _)) => Ok(()),
            Some((code, _)) => Err(spawn_error(
                editor.id,
                &target,
                &launch.command,
                &launch.args,
                format!("{} exited with status {code}", launch.command),
            )),
            None => Err(spawn_error(
                editor.id,
                &target,
                &launch.command,
                &launch.args,
                format!("{} did not finish", launch.command),
            )),
        };
    }
    host.spawn_detached(&launch.command, &launch.args)
        .map_err(|cause| spawn_error(editor.id, &target, &launch.command, &launch.args, cause))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(style: LaunchStyle, target: &str, position: Option<Position>) -> Vec<String> {
        command_args(style, target, false, Some("/root"), position)
    }

    #[test]
    fn builds_the_original_arguments() {
        assert_eq!(
            args(LaunchStyle::Goto, "/a/b.ts:12:3", None),
            ["--goto", "/a/b.ts:12:3"]
        );
        assert_eq!(args(LaunchStyle::Goto, "/a/b.ts", None), ["/a/b.ts"]);
        let at = Some(Position {
            line: Some(4),
            column: Some(2),
        });
        assert_eq!(
            args(LaunchStyle::Goto, "/a/b.ts", at),
            ["--goto", "/a/b.ts:4:2"]
        );
        assert_eq!(args(LaunchStyle::Goto, "/a/b:12", at), ["/a/b:12"]);
        assert_eq!(
            args(LaunchStyle::Goto, "/a/12:b.ts", at),
            ["--goto", "/a/12:b.ts:4:2"]
        );
        assert_eq!(
            args(LaunchStyle::LineColumn, "/a/b.ts", at),
            ["/root", "--line", "4", "--column", "1", "/a/b.ts"]
        );
        assert_eq!(args(LaunchStyle::LineColumn, "/a/b.ts", None), ["/a/b.ts"]);
        assert_eq!(
            args(LaunchStyle::DirectPath, "/a/b.ts", at),
            ["/a/b.ts:4:2"]
        );
        assert_eq!(
            command_args(LaunchStyle::Goto, "/a", true, None, at),
            ["--new-window", "/a"]
        );
    }

    #[test]
    fn numeric_segments_follow_javascript() {
        assert!(js_numeric(""));
        assert!(js_numeric(" 12 "));
        assert!(js_numeric("0x1f"));
        assert!(!js_numeric("b.ts"));
        assert!(!js_numeric("inf"));
    }

    #[test]
    fn editor_table_matches_the_original() {
        let ids: Vec<_> = EDITORS.iter().map(|editor| editor.id).collect();
        assert_eq!(ids.len(), 22);
        assert_eq!(ids[0], "cursor");
        assert_eq!(ids[20], "file-manager");
        assert_eq!(ids[21], "devin");
    }
}
