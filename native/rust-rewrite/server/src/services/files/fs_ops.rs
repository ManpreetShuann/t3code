//! `projects.readFile`, `projects.writeFile` and `filesystem.getMetadata`,
//! after the original `WorkspaceFileSystem`.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use serde_json::{Value, json};

use super::paths::{
    Access, display, is_git_metadata_name, is_network_path, is_not_found, normalize, resolve_within,
};
use super::wire::{
    Cause, FileFailure, GetMetadataInput, ReadFileInput, WriteFileInput, file_error,
};

const READ_FILE_MAX_BYTES: u64 = 1024 * 1024;
const UTF8_BOM: [u8; 3] = [0xef, 0xbb, 0xbf];

pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .expect("a files task panicked")
}

pub async fn read_file(access: Access, input: ReadFileInput) -> Result<Value, Value> {
    blocking(move || {
        read(&access, &input)
            .map_err(|failure| file_error(false, &input.cwd, &input.relative_path, failure))
    })
    .await
}

pub async fn write_file(access: Access, input: WriteFileInput) -> Result<Value, Value> {
    blocking(move || {
        write(&access, &input)
            .map_err(|failure| file_error(true, &input.cwd, &input.relative_path, failure))
    })
    .await
}

pub async fn get_metadata(access: Access, input: GetMetadataInput) -> Value {
    blocking(move || {
        let mut known: HashMap<&str, Value> = HashMap::new();
        let entries: Vec<Value> = input
            .paths
            .iter()
            .map(|path| {
                known
                    .entry(path)
                    .or_insert_with(|| metadata_for(&access, path))
                    .clone()
            })
            .collect();
        json!({ "entries": entries })
    })
    .await
}

fn unknown_workspace(cwd: &str) -> FileFailure {
    FileFailure::OutsideRoot(Cause::new(
        "UnknownWorkspaceError",
        format!(
            "'{cwd}' is not a registered project, a tracked folder, a managed worktree, or a thread's worktree."
        ),
    ))
}

fn operation(
    operation: &'static str,
    resolved: &Path,
    operation_path: impl AsRef<Path>,
    cause: io::Error,
) -> FileFailure {
    FileFailure::Operation {
        resolved: display(resolved),
        operation,
        operation_path: display(operation_path.as_ref()),
        cause: cause.to_string(),
    }
}

struct ReadTarget {
    relative_path: String,
    /// `None` for an absent optional file.
    real: Option<PathBuf>,
    /// A link took a workspace path outside the root, where writes are refused.
    outside_root: bool,
}

fn resolve_read_target(access: &Access, input: &ReadFileInput) -> Result<ReadTarget, FileFailure> {
    let requested = input.relative_path.as_str();
    let host_path = if requested.starts_with("~/") || requested.starts_with("~\\") {
        access.expand_home(requested)
    } else {
        PathBuf::from(requested)
    };
    let cwd = access.resolve(&input.cwd);
    let outside = || FileFailure::outside_root(requested);
    if is_network_path(requested) && !normalize(&host_path).starts_with(&cwd) {
        return Err(outside());
    }
    if host_path.is_absolute() {
        if !access.allows(&normalize(&host_path)) {
            return Err(outside());
        }
        // Absolute paths keep POSIX `link/..` semantics, so the named path resolves as written.
        let real = match fs::canonicalize(&host_path) {
            Ok(real) if access.allows(&real) => Some(real),
            Ok(_) => return Err(outside()),
            Err(error) if input.allow_missing && error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(operation("realpath-target", &host_path, &host_path, error)),
        };
        return Ok(ReadTarget {
            relative_path: requested.to_owned(),
            real,
            outside_root: false,
        });
    }

    let (absolute, relative_path) = resolve_within(&cwd, requested).ok_or_else(outside)?;
    let absent = |relative_path: String| ReadTarget {
        relative_path,
        real: None,
        outside_root: false,
    };
    if !access.allows(&cwd) {
        return Err(unknown_workspace(&input.cwd));
    }
    let real_root = match fs::canonicalize(&cwd) {
        Ok(real) if access.allows(&real) => real,
        Ok(_) => return Err(unknown_workspace(&input.cwd)),
        // Storage cleanup removes idle worktrees but keeps their path.
        Err(error) if input.allow_missing && error.kind() == io::ErrorKind::NotFound => {
            return Ok(absent(relative_path));
        }
        Err(error) => {
            return Err(operation(
                "realpath-workspace-root",
                &absolute,
                &input.cwd,
                error,
            ));
        }
    };

    // Like writes, missing reads resolve their nearest existing ancestor;
    // an existing entry that cannot resolve is a dangling link, not absence.
    let mut candidate = absolute.clone();
    let (real_target, exists) = loop {
        match fs::canonicalize(&candidate) {
            Ok(real) => {
                let rest = absolute.strip_prefix(&candidate).unwrap_or(Path::new(""));
                break (join_rest(real, rest), candidate == absolute);
            }
            Err(error) => {
                let missing = input.allow_missing
                    && error.kind() == io::ErrorKind::NotFound
                    && match fs::symlink_metadata(&candidate) {
                        Ok(_) => false,
                        Err(lstat) => lstat.kind() == io::ErrorKind::NotFound,
                    };
                match candidate.parent() {
                    Some(parent) if missing => candidate = parent.to_path_buf(),
                    _ => return Err(operation("realpath-target", &absolute, &absolute, error)),
                }
            }
        }
    };
    let outside_root = !real_target.starts_with(&real_root);
    if outside_root && (is_network_path(&display(&real_target)) || !access.allows(&real_target)) {
        return Err(FileFailure::Escape {
            resolved: display(&real_target),
            resolved_root: display(&real_root),
        });
    }
    Ok(ReadTarget {
        relative_path,
        real: exists.then_some(real_target),
        outside_root,
    })
}

/// `real` with the missing tail added; an empty tail adds no trailing separator.
fn join_rest(real: PathBuf, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        real
    } else {
        real.join(rest)
    }
}

#[cfg(unix)]
fn open_options(options: &mut fs::OpenOptions, flags: rustix::fs::OFlags) -> &mut fs::OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(flags.bits() as i32)
}

#[cfg(not(unix))]
fn open_options(options: &mut fs::OpenOptions, _flags: ()) -> &mut fs::OpenOptions {
    options
}

/// Non-blocking, so a FIFO with no writer cannot hang the request before the stat refuses it.
fn open_for_read(path: &Path, follow: bool) -> io::Result<File> {
    #[cfg(unix)]
    let flags = if follow {
        rustix::fs::OFlags::NONBLOCK
    } else {
        rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW
    };
    #[cfg(not(unix))]
    let flags = {
        let _ = follow;
    };
    open_options(fs::OpenOptions::new().read(true), flags).open(path)
}

fn read(access: &Access, input: &ReadFileInput) -> Result<Value, FileFailure> {
    let target = resolve_read_target(access, input)?;
    let absent = || {
        json!({
            "relativePath": target.relative_path,
            "contents": "",
            "byteLength": 0,
            "truncated": false,
            "exists": false,
        })
    };
    let Some(real) = target.real.as_deref() else {
        return Ok(absent());
    };
    // The server's own state answers as a path outside the root, as in the original.
    if !access.allows(real) {
        return Err(FileFailure::outside_root(&input.relative_path));
    }
    let mut file = match open_for_read(real, true) {
        Ok(file) => file,
        Err(error) if input.allow_missing && error.kind() == io::ErrorKind::NotFound => {
            return Ok(absent());
        }
        Err(error) => return Err(operation("open", real, real, error)),
    };
    let meta = file
        .metadata()
        .map_err(|error| operation("stat", real, real, error))?;
    if !meta.is_file() {
        return Err(FileFailure::NotFile {
            resolved: display(real),
        });
    }
    let size = meta.len();
    let mut bytes = Vec::with_capacity(size.min(READ_FILE_MAX_BYTES) as usize);
    (&mut file)
        .take(READ_FILE_MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| operation("read", real, real, error))?;
    let truncated = size > READ_FILE_MAX_BYTES;
    let binary = || FileFailure::Binary {
        resolved: display(real),
    };
    // Native preview extension. Use the same authorized handle and byte cap
    // as text reads. Never offer a truncated raster to an image decoder.
    if input.image_preview
        && let Some(mime) = file_header_mime_type(&bytes[..bytes.len().min(512)])
        && mime.starts_with("image/")
    {
        use base64::{Engine, engine::general_purpose::STANDARD};
        return Ok(json!({
            "relativePath": target.relative_path,
            "byteLength": size,
            "truncated": truncated,
            "readOnly": true,
            "mimeType": mime,
            "imageBase64": (!truncated).then(|| STANDARD.encode(&bytes)),
        }));
    }
    let contents = decode_text(&bytes, truncated).ok_or_else(binary)?;
    let mut result = json!({
        "relativePath": target.relative_path,
        "contents": contents,
        "byteLength": size,
        "truncated": truncated,
    });
    if target.outside_root {
        result["readOnly"] = true.into();
    }
    Ok(result)
}

/// Fatal UTF-8 decoding, as the original's `TextDecoder`: a NUL byte or an
/// invalid sequence is binary, the BOM is dropped, and a character the read
/// limit split is dropped instead of rejected.
fn decode_text(bytes: &[u8], truncated: bool) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    let bytes = bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn write(access: &Access, input: &WriteFileInput) -> Result<Value, FileFailure> {
    let cwd = access.resolve(&input.cwd);
    let real_root = match fs::canonicalize(&cwd) {
        Ok(real) if access.allows(&cwd) && access.allows(&real) => real,
        _ => return Err(unknown_workspace(&input.cwd)),
    };
    let (absolute, relative_path) = resolve_within(&cwd, &input.relative_path)
        .ok_or_else(|| FileFailure::outside_root(&input.relative_path))?;
    let segments: Vec<_> = absolute
        .strip_prefix(&cwd)
        .unwrap_or(Path::new(""))
        .components()
        .collect();

    // Resolve the deepest existing ancestor; a dangling link is refused, not created through.
    let mut real_target = None;
    for depth in (1..=segments.len()).rev() {
        let candidate: PathBuf = real_root.join(segments[..depth].iter().collect::<PathBuf>());
        match fs::canonicalize(&candidate) {
            Ok(real) => {
                let rest: PathBuf = segments[depth..].iter().collect();
                real_target = Some(join_rest(real, &rest));
                break;
            }
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound
                    || fs::symlink_metadata(&candidate).is_ok()
                {
                    return Err(operation("realpath-target", &absolute, &absolute, error));
                }
            }
        }
    }
    let named_target: PathBuf = real_root.join(segments.iter().collect::<PathBuf>());
    let real_target = real_target.unwrap_or_else(|| named_target.clone());
    let in_git = |checked: &Path| {
        in_git_folder(access, checked)
            .map_err(|error| operation("stat", &real_target, checked, error))
    };
    // The named path is checked too: a `.git/config` link resolves the `.git` away.
    if !real_target.starts_with(&real_root)
        || !access.allows(&real_target)
        || in_git(&real_target)?
        || in_git(&named_target)?
    {
        return Err(FileFailure::Escape {
            resolved: display(&real_target),
            resolved_root: display(&real_root),
        });
    }

    let replaces_file = real_target.exists();
    // Reads decode the BOM away, so an editor save would otherwise drop it.
    let keeps_bom =
        replaces_file && !input.contents.starts_with('\u{feff}') && starts_with_bom(&real_target);
    let parent = real_target.parent().unwrap_or(&real_root);
    fs::create_dir_all(parent)
        .map_err(|error| operation("make-directory", &real_target, parent, error))?;
    let write_result = (|| {
        #[cfg(unix)]
        let flags = rustix::fs::OFlags::NOFOLLOW;
        #[cfg(not(unix))]
        let flags = ();
        // A link swapped in after the checks is not followed.
        let mut file = open_options(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
            flags,
        )
        .open(&real_target)?;
        if keeps_bom {
            file.write_all(&UTF8_BOM)?;
        }
        file.write_all(input.contents.as_bytes())
    })();
    write_result.map_err(|error| operation("write-file", &real_target, &real_target, error))?;
    Ok(json!({ "relativePath": relative_path }))
}

fn starts_with_bom(path: &Path) -> bool {
    let mut header = [0u8; 3];
    open_for_read(path, false)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header == UTF8_BOM)
}

/// Git folders, including renamed bare repositories whose config and hooks can
/// run code. Stops at a linked worktree's `.git` file, and at the edge of what
/// this server may touch.
fn in_git_folder(access: &Access, path: &Path) -> io::Result<bool> {
    if path
        .components()
        .any(|component| is_git_metadata_name(&component.as_os_str().to_string_lossy()))
    {
        return Ok(true);
    }
    let mut folder = path.parent();
    while let Some(dir) = folder {
        if !access.allows(dir) {
            return Ok(false);
        }
        let probe = |name: &str| match fs::symlink_metadata(dir.join(name)) {
            Ok(meta) => Ok(Some(meta)),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        };
        let head = probe("HEAD")?;
        let commondir = probe("commondir")?;
        let objects = probe("objects")?;
        let refs = probe("refs")?;
        let dot_git = probe(".git")?;
        if head.is_some() && (commondir.is_some() || (objects.is_some() && refs.is_some())) {
            return Ok(true);
        }
        if dot_git.is_some_and(|meta| meta.is_file()) {
            return Ok(false);
        }
        folder = dir.parent();
    }
    Ok(false)
}

fn metadata_for(access: &Access, requested: &str) -> Value {
    let expanded = access.expand_home(requested);
    // Never touch a network path: Windows would sign in to its host.
    if !expanded.is_absolute() || is_network_path(&display(&expanded)) {
        return Value::Null;
    }
    if !access.allows(&normalize(&expanded)) {
        return Value::Null;
    }
    match fs::canonicalize(&expanded) {
        Ok(real) if access.allows(&real) => {}
        _ => return Value::Null,
    }
    let Ok(meta) = fs::metadata(&expanded) else {
        return Value::Null;
    };
    if meta.is_dir() {
        return json!({ "kind": "directory" });
    }
    if !meta.is_file() {
        return json!({ "kind": "other" });
    }
    let mut entry = json!({ "kind": "file", "byteLength": meta.len() });
    if extension_is_empty(&expanded)
        && meta.len() > 0
        && let Some(mime) = sniff_mime_type(&expanded)
    {
        entry["mimeType"] = mime.into();
    }
    entry
}

/// Node's `path.extname(...) === ""`: no dot past the leading ones of the name.
fn extension_is_empty(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let stem = name.trim_start_matches('.');
    !stem.contains('.') || name == ".."
}

fn sniff_mime_type(path: &Path) -> Option<&'static str> {
    let file = open_for_read(path, true).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut header = Vec::with_capacity(512);
    file.take(512).read_to_end(&mut header).ok()?;
    file_header_mime_type(&header)
}

/// `fileHeaderMimeType`: images, zip, PDF, SQLite, then the shebang interpreter.
pub fn file_header_mime_type(bytes: &[u8]) -> Option<&'static str> {
    let at = |signature: &[u8], offset: usize| {
        bytes
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(signature))
    };
    if at(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0) {
        return Some("image/png");
    }
    if at(&[0xff, 0xd8, 0xff], 0) {
        return Some("image/jpeg");
    }
    if at(b"GIF87a", 0) || at(b"GIF89a", 0) {
        return Some("image/gif");
    }
    if at(b"RIFF", 0) && at(b"WEBP", 8) {
        return Some("image/webp");
    }
    if at(&[0x50, 0x4b, 0x03, 0x04], 0) || at(&[0x50, 0x4b, 0x05, 0x06], 0) {
        return Some("application/zip");
    }
    let header = String::from_utf8_lossy(bytes);
    if header.starts_with("%PDF-") {
        return Some("application/pdf");
    }
    if header.starts_with("SQLite format 3\0") {
        return Some("application/vnd.sqlite3");
    }
    static SHEBANG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^#![ \t]*([^ \t\n]+)([^\n]*)").expect("valid regex"));
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?:[^\s"']+|"[^"]*"|'[^']*')+"#).expect("valid regex"));
    static SPLIT_STRING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:-S|--split-string=)(.+)$").expect("valid regex"));
    static OPTION_WITH_VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:-[iv0]*[uaCP]|--argv0|--unset|--chdir)$").expect("valid regex")
    });
    let captures = SHEBANG.captures(&header)?;
    let command = captures.get(1).map_or("", |m| m.as_str());
    let args = captures.get(2).map_or("", |m| m.as_str());
    let executable = command.rsplit('/').next().unwrap_or(command);
    let mut interpreter = executable.to_owned();
    if executable == "env" {
        // env runs its first operand; options and NAME=value come before it.
        let mut words: Vec<String> = WORD
            .find_iter(args)
            .map(|word| word.as_str().replace(['"', '\''], ""))
            .collect();
        let mut index = 0;
        while index < words.len() {
            let word = words[index].clone();
            if let Some(split) = SPLIT_STRING.captures(&word).and_then(|c| c.get(1)) {
                words[index] = split.as_str().to_owned();
            } else if word.starts_with('-') || word.contains('=') {
                index += if OPTION_WITH_VALUE.is_match(&word) {
                    2
                } else {
                    1
                };
            } else {
                break;
            }
        }
        interpreter = words.get(index).cloned().unwrap_or_default();
    }
    let mentions =
        |pattern: &str| Regex::new(pattern).is_ok_and(|regex| regex.is_match(&interpreter));
    if mentions(r"\bpython[\d.]*\b") {
        Some("text/x-python")
    } else if mentions(r"\b(?:node|nodejs)\b") {
        Some("text/javascript")
    } else if mentions(r"\bruby\b") {
        Some("text/x-ruby")
    } else if mentions(r"\b(?:sh|bash|zsh|fish)\b") {
        Some("text/x-shellscript")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_a_fatal_text_decoder() {
        assert_eq!(decode_text(b"\xef\xbb\xbfhi", false), Some("hi"));
        assert_eq!(decode_text(b"a\0b", false), None);
        assert_eq!(decode_text(b"caf\xc3", false), None);
        assert_eq!(decode_text(b"caf\xc3", true), Some("caf"));
        assert_eq!(decode_text(b"\xff\xfe", true), None);
    }

    #[test]
    fn sniffs_headers_and_shebang_interpreters() {
        assert_eq!(
            file_header_mime_type(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(
            file_header_mime_type(b"RIFF\0\0\0\0WEBPVP8"),
            Some("image/webp")
        );
        assert_eq!(file_header_mime_type(b"%PDF-1.7"), Some("application/pdf"));
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env python3\n"),
            Some("text/x-python")
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env -S node --experimental\n"),
            Some("text/javascript")
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env -u HOME FOO=1 ruby\n"),
            Some("text/x-ruby")
        );
        assert_eq!(
            file_header_mime_type(b"#!/bin/bash\n"),
            Some("text/x-shellscript")
        );
        assert_eq!(file_header_mime_type(b"#!/usr/bin/perl\n"), None);
        assert_eq!(file_header_mime_type(b"plain text"), None);
    }

    #[test]
    fn extension_rules_follow_node() {
        assert!(extension_is_empty(Path::new("/a/Makefile")));
        assert!(extension_is_empty(Path::new("/a/.bashrc")));
        assert!(!extension_is_empty(Path::new("/a/.eslintrc.json")));
        assert!(!extension_is_empty(Path::new("/a/main.rs")));
    }
}
