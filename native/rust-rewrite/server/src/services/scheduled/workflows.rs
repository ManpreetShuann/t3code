//! The original's workflows behind the Labs switch (`WorkflowRuntime.gate`)
//! and its definition files (`WorkflowDefinitions`).
//!
//! Off, every request is refused as the original refuses it. On, the folder
//! of definition files is read, listed and changed as in the original, but
//! the port has no engine that runs TypeScript definitions: no file loads,
//! so a save is refused like one whose file fails to load, and the run side
//! is the original's `disabled` service, which has no runs to show.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::services::Dispatch;

pub const OFF: &str = "Workflows are off on this server. Turn them on in its Settings → Labs → Workflows, or without a desktop, set \"workflowsEnabled\": true in userdata/settings.json in its T3 home (~/.t3 by default).";
const NAMING: &str = "Name the file with letters, digits, dashes, underscores and dots, ending in .ts: for example release.ts.";
/// Why no definition file loads here: the port's stand-in for a load error.
pub const NO_ENGINE: &str =
    "This server cannot load workflow definitions yet: it has no workflow engine.";
/// The definitions folder, `workflows` in the T3 home in the original.
pub const DEFINITIONS_DIR: &str = "workflows";
/// Where the Labs switch is read: `{ "workflowsEnabled": true }`.
pub const SETTINGS_FILE: &str = "settings.json";

const EXTENSIONS: &[&str] = &["ts", "mts", "js", "mjs"];

/// `DEFINITION_FILE`: one name in the folder, never a path.
fn is_definition_file(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut chars = stem.chars();
    EXTENSIONS.contains(&extension)
        && chars.next().is_some_and(word)
        && chars.all(|c| word(c) || c == '.' || c == '-')
}

/// `/^[^.].*\.(ts|mts|js|mjs)$/`: a code file that is not kept out on purpose.
fn is_code_file(name: &str) -> bool {
    let line_break = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    EXTENSIONS.contains(&extension)
        && stem.chars().next().is_some_and(|c| c != '.')
        && !stem.chars().skip(1).any(line_break)
}

#[derive(Clone, Debug, PartialEq)]
struct Problem {
    message: String,
    file: Option<String>,
}

impl Problem {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            file: None,
        }
    }

    fn in_file(message: impl Into<String>, file: &str) -> Self {
        Self {
            message: message.into(),
            file: Some(file.to_owned()),
        }
    }

    fn to_json(&self) -> Value {
        match &self.file {
            Some(file) => json!({"message": self.message, "file": file}),
            None => json!({"message": self.message}),
        }
    }

    fn told(&self) -> String {
        match &self.file {
            Some(file) => format!("{file}: {}", self.message),
            None => self.message.clone(),
        }
    }
}

fn problems_json(problems: &[Problem]) -> Value {
    Value::Array(problems.iter().map(Problem::to_json).collect())
}

fn refusal(problems: &[Problem]) -> Value {
    json!({"changed": false, "problems": problems_json(problems)})
}

/// What the original's runtime keeps of the folder between rescans.
#[derive(Default)]
struct Folder {
    on: bool,
    /// Each file as last read, so one that did not change is not read as new.
    seen: HashMap<String, String>,
    /// Files that did not load, in the order they were first found so.
    broken: Vec<(String, Problem)>,
    /// Code files that are not loaded because of their name.
    misnamed: Vec<Problem>,
    revision: u64,
}

impl Folder {
    fn broken(&self, name: &str) -> Option<&Problem> {
        self.broken
            .iter()
            .find(|(file, _)| file == name)
            .map(|(_, problem)| problem)
    }
}

/// `{ revision, problem }`, sent to every open subscription when it changes.
type DefinitionState = (u64, Option<String>);

pub struct Workflows {
    state_dir: PathBuf,
    directory: PathBuf,
    folder: Mutex<Folder>,
    state: watch::Sender<DefinitionState>,
}

/// Listed in the order JavaScript sorts strings: by UTF-16 code unit.
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    names
}

fn read_lossy(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// A stream that sends `initial` and stays open until the client leaves.
fn held_open(initial: Value) -> Dispatch {
    let (sender, updates) = mpsc::channel(1);
    tokio::spawn(async move { sender.closed().await });
    Dispatch::Stream {
        initial: vec![initial],
        updates,
    }
}

impl Workflows {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            directory: state_dir.join(DEFINITIONS_DIR),
            folder: Mutex::new(Folder::default()),
            state: watch::Sender::new((0, None)),
        }
    }

    /// The Labs switch, off unless the settings file turns it on.
    pub fn enabled(&self) -> bool {
        read_lossy(&self.state_dir.join(SETTINGS_FILE))
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|settings| settings.get("workflowsEnabled")?.as_bool())
            .unwrap_or(false)
    }

    /// The folder's state while workflows are on, rescanned as the original's
    /// file watcher would have; `None` while they are off. Turning on starts
    /// over, as the original starts a fresh runtime.
    fn live(&self) -> Option<MutexGuard<'_, Folder>> {
        let mut folder = self
            .folder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.enabled() {
            folder.on = false;
            return None;
        }
        if !folder.on {
            *folder = Folder {
                on: true,
                ..Folder::default()
            };
            self.state.send_replace((0, None));
            let _ = fs::create_dir_all(&self.directory);
        }
        self.rescan(&mut folder);
        Some(folder)
    }

    /// Every name in the folder; a folder that is not there yet is empty.
    fn entries(&self) -> std::io::Result<Vec<String>> {
        if !self.directory.exists() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        Ok(sorted(names))
    }

    /// The original's `reload`. False when the folder could not be listed.
    fn rescan(&self, folder: &mut Folder) -> bool {
        let Ok(listed) = self.entries() else {
            return false;
        };
        let present: Vec<&String> = listed
            .iter()
            .filter(|name| is_definition_file(name))
            .collect();
        let misnamed: Vec<Problem> = listed
            .iter()
            .filter(|name| is_code_file(name) && !is_definition_file(name))
            .map(|name| Problem::in_file(format!("It is not loaded. {NAMING}"), name))
            .collect();
        let renamed = misnamed
            .iter()
            .map(|problem| &problem.file)
            .ne(folder.misnamed.iter().map(|problem| &problem.file));
        folder.misnamed = misnamed;
        let mut changed = false;
        for name in &present {
            let Some(source) = read_lossy(&self.directory.join(name.as_str())) else {
                continue;
            };
            if folder.seen.get(name.as_str()) == Some(&source) {
                continue;
            }
            changed = true;
            folder.seen.insert((*name).clone(), source);
            let problem = Problem::in_file(NO_ENGINE, name);
            match folder.broken.iter_mut().find(|(file, _)| file == *name) {
                Some(entry) => entry.1 = problem,
                None => folder.broken.push(((*name).clone(), problem)),
            }
        }
        let gone: Vec<String> = folder
            .seen
            .keys()
            .filter(|known| !present.contains(known))
            .cloned()
            .collect();
        for name in gone {
            folder.seen.remove(&name);
            folder.broken.retain(|(file, _)| *file != name);
            changed = true;
        }
        if changed || renamed {
            self.report(folder);
        }
        true
    }

    fn report(&self, folder: &mut Folder) {
        folder.revision += 1;
        let told: Vec<String> = folder
            .broken
            .iter()
            .map(|(_, problem)| problem)
            .chain(&folder.misnamed)
            .map(Problem::told)
            .collect();
        let problem = (!told.is_empty()).then(|| told.join("\n"));
        self.state.send_replace((folder.revision, problem));
    }

    fn directory_text(&self) -> String {
        self.directory.to_string_lossy().into_owned()
    }

    /// `workflows.getDefinition`.
    pub fn read(&self) -> Value {
        let Some(folder) = self.live() else {
            return json!({
                "directory": self.directory_text(),
                "single": false,
                "files": [],
                "problems": [{"message": OFF}],
                "revision": 0,
                "problem": null,
            });
        };
        let names = self.entries().unwrap_or_default();
        let files: Vec<Value> = names
            .iter()
            .filter(|name| is_definition_file(name))
            .map(|name| {
                let problems: Vec<Problem> = folder.broken(name).cloned().into_iter().collect();
                json!({
                    "name": name,
                    "source": read_lossy(&self.directory.join(name)).unwrap_or_default(),
                    "workflows": [],
                    "problems": problems_json(&problems),
                })
            })
            .collect();
        let (revision, problem) = self.state.borrow().clone();
        json!({
            "directory": self.directory_text(),
            "single": false,
            "files": files,
            "problems": problems_json(&folder.misnamed),
            "revision": revision,
            "problem": problem,
        })
    }

    /// `workflows.saveDefinition`. The original writes a file only once it
    /// loads, and nothing loads here.
    pub fn save(&self, name: &str, _source: &str) -> Value {
        if self.live().is_none() {
            return refusal(&[Problem::new(OFF)]);
        }
        if !is_definition_file(name) {
            return refusal(&[Problem::new(NAMING)]);
        }
        refusal(&[Problem::in_file(NO_ENGINE, name)])
    }

    /// `workflows.deleteDefinition`. No run can need what a file that never
    /// loaded defines, so only the name and the removal can refuse it.
    pub fn remove(&self, name: &str) -> Value {
        let Some(mut folder) = self.live() else {
            return refusal(&[Problem::new(OFF)]);
        };
        if !is_definition_file(name) {
            return refusal(&[Problem::new(NAMING)]);
        }
        if let Err(error) = fs::remove_file(self.directory.join(name)) {
            return refusal(&[Problem::new(format!("Could not delete {name}: {error}"))]);
        }
        let problems = if self.rescan(&mut folder) {
            folder.broken(name).cloned().into_iter().collect()
        } else {
            vec![Problem::new(format!(
                "{} could not be read just now, so the change does not run yet.",
                self.directory_text()
            ))]
        };
        json!({"changed": true, "problems": problems_json(&problems)})
    }

    /// `workflows.get`: no run exists without an engine.
    pub fn get(&self, run_id: &str) -> Result<Value, String> {
        match self.live() {
            None => Err(OFF.to_owned()),
            Some(_) => Err(format!("Workflow run {run_id} was not found.")),
        }
    }

    /// `workflows.about`.
    pub fn about(&self) -> Result<Value, String> {
        match self.live() {
            None => Err(OFF.to_owned()),
            Some(_) => Ok(json!({"runs": [], "questions": []})),
        }
    }

    /// `workflows.subscribe`: the empty list, and while on, again with the
    /// definitions' state each time it changes. Whole lists and `changes`
    /// frames are the same while there are no runs.
    pub fn subscribe(self: &Arc<Self>) -> Dispatch {
        let empty = json!({"workflows": [], "runs": [], "questions": []});
        self.follow(empty, |frame, (revision, problem)| {
            let mut frame = frame.clone();
            frame["definition"] = json!({"revision": revision, "problem": problem});
            frame
        })
    }

    /// `workflows.counts`: nothing is going on; sent again whenever the
    /// definitions change, as the original restarts its engine's stream.
    pub fn counts(self: &Arc<Self>) -> Dispatch {
        let zero = json!({"needsYou": 0, "active": 0, "total": 0});
        self.follow(zero, |frame, _| frame.clone())
    }

    fn follow(
        self: &Arc<Self>,
        off_frame: Value,
        frame: fn(&Value, &DefinitionState) -> Value,
    ) -> Dispatch {
        let Some(folder) = self.live() else {
            return held_open(off_frame);
        };
        // Subscribed while the folder is held, so no change slips between.
        let mut changed = self.state.subscribe();
        let initial = frame(&off_frame, &changed.borrow_and_update());
        drop(folder);
        let (sender, updates) = mpsc::channel(8);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = changed.changed() => if result.is_err() { break },
                    () = sender.closed() => break,
                }
                let next = frame(&off_frame, &changed.borrow_and_update());
                if sender.send(vec![next]).await.is_err() {
                    break;
                }
            }
        });
        Dispatch::Stream {
            initial: vec![initial],
            updates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_names_match_the_original_pattern() {
        for name in ["release.ts", "a.mjs", "_x.js", "R2-d2.v1.mts", "9.ts"] {
            assert!(is_definition_file(name), "{name}");
        }
        for name in [
            ".hidden.ts",
            "-a.ts",
            "a b.ts",
            "a.tsx",
            "ts",
            "../a.ts",
            "a/b.ts",
            "é.ts",
        ] {
            assert!(!is_definition_file(name), "{name}");
        }
        assert!(is_code_file("a b.ts"));
        assert!(is_code_file("-a.ts"));
        assert!(!is_code_file(".hidden.ts"));
        assert!(!is_code_file("readme.md"));
        assert!(!is_code_file(".ts"));
    }

    #[test]
    fn utf16_order_matches_javascript() {
        // U+1F600 is a surrogate pair, so it sorts before U+FF5E in UTF-16
        // and after it in UTF-8.
        let names = sorted(vec![
            "\u{FF5E}.ts".into(),
            "\u{1F600}.ts".into(),
            "B.ts".into(),
            "a.ts".into(),
        ]);
        assert_eq!(names, ["B.ts", "a.ts", "\u{1F600}.ts", "\u{FF5E}.ts"]);
    }
}
