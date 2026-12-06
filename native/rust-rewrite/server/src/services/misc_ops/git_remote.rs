//! The git-config and remote-URL helpers a scanned candidate's `git` field needs.
//!
//! Ports `isBareGitConfig` and `parseOriginUrlFromGitConfig` from
//! `packages/shared/src/git.ts`, `normalizeGitRemoteUrl` and
//! `parseGitRemoteRepository` from the same file, and
//! `repositoryPathFromRemoteUrl` from
//! `packages/source-control-core/src/server/SourceControlProvider.ts`.
//!
//! `AgentSessionScanner` spells `remoteKey` with
//! `sourceControlDefinitions.repositoryKeyFromRemote`, which asks each host
//! definition for its own spelling first and falls back to
//! `normalizeGitRemoteUrl`. No definition in the original implements that hook,
//! so this ports the fallback alone; a definition that starts spelling keys
//! differently would have to be added here too.

use std::path::Path;

/// `gitConfigLines`: config lines with backslash continuations joined, and a
/// line left unterminated inside a quoted string dropped.
fn git_config_lines(config_text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut pending = String::new();
    let mut quoted = false;
    for raw in config_text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let mut continued = false;
        if line.ends_with('\\') || !pending.is_empty() {
            let bytes: Vec<char> = line.chars().collect();
            let mut index = 0;
            while index < bytes.len() {
                let char = bytes[index];
                if char == '\\' {
                    continued = true;
                    // A backslash escapes the next character, as the original's
                    // `\\[\s\S]?` token does.
                    index += 2;
                    continue;
                }
                if char == '"' {
                    quoted = !quoted;
                } else if !quoted && (char == '#' || char == ';') {
                    break;
                }
                index += 1;
            }
        }
        if continued {
            let mut joined = pending;
            joined.push_str(&line[..line.len() - 1]);
            pending = joined;
            continue;
        }
        if !quoted {
            lines.push(format!("{pending}{line}"));
        }
        pending = String::new();
        quoted = false;
    }
    if !pending.is_empty() && !quoted {
        lines.push(pending);
    }
    lines
}

const GIT_WHITESPACE: [char; 6] = [' ', '\t', '\n', '\r', '\u{c}', '\u{b}'];

/// `trimGitWhitespace`: Git trims only ASCII whitespace.
fn trim_git_whitespace(value: &str) -> &str {
    value.trim_matches(|char| GIT_WHITESPACE.contains(&char))
}

/// `parseGitConfigValue`: unescapes a value, honouring quotes and comments.
fn parse_git_config_value(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut quoted = false;
    let mut index = 0;
    while index < chars.len() {
        let char = chars[index];
        if char == '\\' && index + 1 < chars.len() {
            out.push(chars[index + 1]);
            index += 2;
            continue;
        }
        if char == '"' {
            quoted = !quoted;
            index += 1;
            continue;
        }
        if !quoted && (char == '#' || char == ';') {
            break;
        }
        out.push(char);
        index += 1;
    }
    trim_git_whitespace(&out).to_owned()
}

/// `isTrueGitConfigValue`: Git's boolean parser, integers included.
fn is_true_git_config_value(value: &str) -> bool {
    if value == "true" || value == "yes" || value == "on" {
        return true;
    }
    let (sign, rest) = match value.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, value.strip_prefix('+').unwrap_or(value)),
    };
    let (digits, scale) = match rest.chars().last() {
        Some('k') => (&rest[..rest.len() - 1], 1024i64),
        Some('m') => (&rest[..rest.len() - 1], 1024 * 1024),
        Some('g') => (&rest[..rest.len() - 1], 1024 * 1024 * 1024),
        _ => (rest, 1),
    };
    let magnitude = if let Some(hex) = digits.strip_prefix("0x") {
        if hex.is_empty() || !hex.chars().all(|char| char.is_ascii_hexdigit()) {
            return false;
        }
        i64::from_str_radix(hex, 16).ok()
    } else if digits.starts_with('0') {
        if !digits.chars().all(|char| ('0'..='7').contains(&char)) {
            return false;
        }
        i64::from_str_radix(digits, 8).ok()
    } else if digits.starts_with(['1', '2', '3', '4', '5', '6', '7', '8', '9'])
        && digits.chars().all(|char| char.is_ascii_digit())
    {
        digits.parse().ok()
    } else {
        None
    };
    let Some(magnitude) = magnitude else {
        return false;
    };
    let number = magnitude.saturating_mul(scale).saturating_mul(sign);
    // Git's boolean parser accepts integers only within its signed 32-bit range.
    number != 0 && (-2_147_483_648..=2_147_483_647).contains(&number)
}

/// `isBareGitConfig`: whether `core.bare` is on.
pub fn is_bare_git_config(config_text: &str) -> bool {
    let mut in_core = false;
    let mut bare = false;
    for raw_line in git_config_lines(config_text) {
        let mut line = raw_line.trim().to_owned();
        // Git accepts the first setting on the section header's own line.
        if let Some(rest) = line.strip_prefix('[') {
            match rest.split_once(']') {
                Some((name, tail)) => {
                    in_core = name.trim().to_lowercase() == "core";
                    line = tail.trim().to_owned();
                }
                None => continue,
            }
        }
        if !in_core {
            continue;
        }
        if line
            .get(..4)
            .is_none_or(|key| !key.eq_ignore_ascii_case("bare"))
        {
            continue;
        }
        let rest = line[4..].trim_start_matches([' ', '\t']);
        let value = if rest.is_empty() || rest.starts_with(['#', ';']) {
            String::from("true")
        } else if let Some(assigned) = rest.strip_prefix('=') {
            // The value keeps its own case for quoting, but Git compares it lower case.
            parse_git_config_value(assigned).to_lowercase()
        } else {
            continue;
        };
        bare = is_true_git_config_value(&value);
    }
    bare
}

/// The `[remote "name"]` section a header line opens, with the rest of the line.
fn remote_section_header(line: &str) -> Option<(Option<String>, String)> {
    let rest = line.strip_prefix('[')?;
    let (inside, tail) = rest.split_once(']')?;
    let tail = trim_git_whitespace(tail).to_owned();
    let inside = trim_git_whitespace(inside);
    let Some(keyword) = inside.get(..6) else {
        return Some((None, tail));
    };
    if !keyword.eq_ignore_ascii_case("remote") {
        return Some((None, tail));
    }
    let after = &inside[6..];
    // Git lower-cases a legacy dotted subsection and preserves a quoted one's case.
    if let Some(dotted) = after.strip_prefix('.') {
        if dotted.is_empty() || dotted.chars().any(char::is_whitespace) {
            return Some((None, tail));
        }
        return Some((Some(dotted.to_lowercase()), tail));
    }
    let quoted = after.trim_start_matches(|c| GIT_WHITESPACE.contains(&c));
    if quoted.len() == after.len() {
        // The original's pattern needs whitespace before a quoted name.
        return Some((None, tail));
    }
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    if inner.is_empty() {
        return Some((None, tail));
    }
    let mut unescaped = String::new();
    let mut chars = inner.chars();
    while let Some(char) = chars.next() {
        if char == '\\' {
            if let Some(next) = chars.next() {
                unescaped.push(next);
            }
        } else {
            unescaped.push(char);
        }
    }
    Some((Some(unescaped), tail))
}

/// `parseOriginUrlFromGitConfig`: origin's URL, else the first remote's.
pub fn parse_origin_url_from_git_config(config_text: &str) -> Option<String> {
    let mut section: Option<String> = None;
    let mut origin_url: Option<String> = None;
    let mut first_remote_url: Option<String> = None;
    for raw_line in git_config_lines(config_text) {
        let mut line = trim_git_whitespace(&raw_line).to_owned();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            match remote_section_header(&line) {
                Some((name, tail)) => {
                    section = name;
                    line = tail;
                }
                None => {
                    section = None;
                    continue;
                }
            }
        }
        let Some(name) = section.as_deref() else {
            continue;
        };
        if line
            .get(..3)
            .is_none_or(|key| !key.eq_ignore_ascii_case("url"))
        {
            continue;
        }
        let rest = line[3..].trim_start_matches([' ', '\t']);
        let Some(assigned) = rest.strip_prefix('=') else {
            continue;
        };
        let url = parse_git_config_value(assigned);
        if url.is_empty() {
            continue;
        }
        if name == "origin" {
            origin_url = origin_url.or(Some(url));
        } else {
            first_remote_url = first_remote_url.or(Some(url));
        }
    }
    origin_url.or(first_remote_url)
}

fn strip_git_suffix(path: &str) -> String {
    match path.len().checked_sub(4) {
        Some(cut) if path[cut..].eq_ignore_ascii_case(".git") => path[..cut].to_owned(),
        _ => path.to_owned(),
    }
}

/// `lowerCaseRemote`.
fn lower_case_remote(value: &str, drop_suffix: bool) -> String {
    let trimmed = value.trim().trim_end_matches('/');
    let dropped = if drop_suffix {
        strip_git_suffix(trimmed)
    } else {
        trimmed.to_owned()
    };
    dropped.to_lowercase()
}

/// `encodeURIComponent`'s unreserved set.
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte)
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = segment.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).ok()
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if is_unreserved(*byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `canonicalPathSegment`: one lower-case spelling of a path segment.
fn canonical_path_segment(segment: &str) -> String {
    match percent_decode(segment) {
        // Lower case before encoding: lower-casing `%C3%84` never reaches the `Ä` it names.
        Some(decoded) => percent_encode(&decoded.to_lowercase()).to_lowercase(),
        None => segment.to_lowercase(),
    }
}

/// `canonicalRepositoryPath`.
fn canonical_repository_path(path: &str) -> String {
    path.split('/')
        .map(canonical_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn has_url_scheme(value: &str) -> bool {
    let lower = value.to_lowercase();
    ["ssh://", "http://", "https://", "git://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// The SCP-style `host:path` of a remote, as `parseGitRemoteRepository` reads it.
fn scp_host_and_path(normalized: &str) -> Option<(String, String)> {
    // A userless one-letter prefix is a Windows drive, not an SCP host.
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let after_user = match normalized.find('@') {
        Some(at) => {
            let user = &normalized[..at];
            if user.is_empty()
                || user.starts_with(['-', '/', '\\', ':'])
                || user.chars().any(|c| "/\\: \t\n\r".contains(c))
            {
                return None;
            }
            &normalized[at + 1..]
        }
        None => normalized,
    };
    let (host, rest) = if let Some(inside) = after_user.strip_prefix('[') {
        // `[2001:db8::1]:owner/name`
        let close = inside.find(']')?;
        let host = &inside[..close];
        if !host
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return None;
        }
        (
            format!("[{host}]"),
            inside.get(close + 1..)?.strip_prefix(':')?,
        )
    } else {
        let colon = after_user.find(':')?;
        let host = &after_user[..colon];
        if host.is_empty() || host.chars().any(|c| "@:/\\[] \t\n\r".contains(c)) {
            return None;
        }
        (host.to_owned(), &after_user[colon + 1..])
    };
    let path = rest.strip_prefix('/').unwrap_or(rest);
    if path.is_empty() || !path.contains('/') {
        return None;
    }
    // `(?:[^/\s]| )+` allows spaces but no other whitespace in a segment.
    if path
        .split('/')
        .any(|segment| segment.chars().any(|c| c.is_whitespace() && c != ' '))
    {
        return None;
    }
    if path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count()
        < 2
    {
        return None;
    }
    if path.starts_with('/') || path.ends_with('/') {
        return None;
    }
    Some((host, path.to_owned()))
}

fn ipv6_hostname(host: &str) -> Option<String> {
    let inner = host.strip_prefix('[')?.strip_suffix(']')?;
    url::Url::parse(&format!("ssh://[{inner}]"))
        .ok()?
        .host_str()
        .map(|host| {
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned()
        })
        .map(|host| format!("[{host}]"))
}

/// `parseGitRemoteRepository`: the host and repository path a remote names.
fn parse_git_remote_repository(value: &str, keep_git_suffix: bool) -> Option<(String, String)> {
    let drop_suffix = |path: &str| {
        if keep_git_suffix {
            path.to_owned()
        } else {
            strip_git_suffix(path)
        }
    };
    let normalized = lower_case_remote(value, false);

    if has_url_scheme(&normalized) {
        let parsed = url::Url::parse(&value.trim().to_lowercase()).ok()?;
        let path = canonical_repository_path(parsed.path().trim_end_matches('/'));
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let host = parsed.host_str().unwrap_or("");
        if !host.is_empty() && segments.len() > 1 {
            return Some((
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned(),
                drop_suffix(&segments.join("/"))
                    .trim_end_matches('/')
                    .to_owned(),
            ));
        }
        return None;
    }

    let (host, raw_path) = scp_host_and_path(&normalized)?;
    let collapsed = {
        let mut out = String::with_capacity(raw_path.len());
        let mut last_slash = false;
        for char in raw_path.chars() {
            if char == '/' {
                if last_slash {
                    continue;
                }
                last_slash = true;
            } else {
                last_slash = false;
            }
            out.push(char);
        }
        out
    };
    let path = drop_suffix(&canonical_repository_path(&collapsed))
        .trim_end_matches('/')
        .to_owned();
    if !host.starts_with('[') {
        return Some((host, path));
    }
    // Spell an IPv6 host as the URL branch does.
    let spelled = ipv6_hostname(&host)?;
    Some((
        spelled
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        path,
    ))
}

/// `normalizeGitRemoteUrl`, which `repositoryKeyFromRemote` falls back to.
pub fn normalize_git_remote_url(value: &str) -> String {
    if let Some((host, path)) = parse_git_remote_repository(value, false) {
        return format!("{host}/{path}");
    }
    // A URL it cannot parse keeps only what names the repository: no password,
    // query or fragment, and a user only over SSH.
    let remote = lower_case_remote(value, true);
    let Some(scheme_end) = remote.find("://") else {
        return remote;
    };
    let scheme = &remote[..scheme_end];
    if scheme.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    {
        return remote;
    }
    let after_scheme = &remote[scheme_end + 3..];
    let body: &str = after_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let (userinfo, rest) = match body.find('@') {
        Some(at) if !body[..at].contains('/') => (&body[..at], &body[at + 1..]),
        _ => ("", body),
    };
    let user = userinfo.split(':').next().unwrap_or("");
    let credential = if scheme == "ssh" && !user.is_empty() {
        format!("{user}@")
    } else {
        String::new()
    };
    lower_case_remote(&format!("{scheme}://{credential}{rest}"), true)
}

/// `repositoryPathFromRemoteUrl`: the `owner/name` path a remote URL names.
pub fn repository_path_from_remote_url(url: Option<&str>) -> Option<String> {
    let remote = url.unwrap_or("").trim();
    let trimmed = if has_url_scheme(remote) {
        remote.split(['?', '#']).next().unwrap_or(remote)
    } else {
        remote
    };
    if trimmed.is_empty() {
        return None;
    }
    let rest = repository_path_prefix(trimmed)?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let rest = match rest.len().checked_sub(4) {
        Some(cut) if rest[cut..].eq_ignore_ascii_case(".git") => &rest[..cut],
        _ => rest,
    };
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|segment| segment.is_empty() || segment.chars().any(char::is_whitespace))
    {
        return None;
    }
    let path = rest.trim();
    (!path.is_empty()).then(|| path.to_owned())
}

/// The repository path left after the prefix alternation of the original's
/// `repositoryPathFromRemoteUrl` regex, taken in that regex's own order:
/// `user@host:`, then `host:`, then `scheme://host/`.
fn repository_path_prefix(trimmed: &str) -> Option<&str> {
    if let Some(at) = trimmed.find('@') {
        let user = &trimmed[..at];
        let after = &trimmed[at + 1..];
        if !user.is_empty()
            && !user.chars().any(|c| "@/:".contains(c) || c.is_whitespace())
            && let Some(colon) = after.find(':')
        {
            let host = &after[..colon];
            if !host.is_empty() && !host.chars().any(|c| ":/".contains(c) || c.is_whitespace()) {
                let rest = &after[colon + 1..];
                return Some(rest.strip_prefix('/').unwrap_or(rest));
            }
        }
    }
    if let Some(colon) = trimmed.find(':') {
        let host = &trimmed[..colon];
        let rest = &trimmed[colon + 1..];
        if host.chars().count() >= 2
            && !host
                .chars()
                .any(|c| "@:/\\".contains(c) || c.is_whitespace())
            && !rest.starts_with(':')
        {
            return Some(rest.strip_prefix('/').unwrap_or(rest));
        }
    }
    let lower = trimmed.to_lowercase();
    for scheme in ["ssh://", "https://", "http://", "git://"] {
        if let Some(after) = lower.strip_prefix(scheme) {
            let host_end = after.find('/')?;
            if host_end == 0 {
                return None;
            }
            return Some(&trimmed[scheme.len() + host_end + 1..]);
        }
    }
    None
}

/// `parseGitfileTarget`: the path a `.git` file points at.
pub fn parse_gitfile_target(contents: &str) -> Option<&str> {
    let target = contents
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\r', '\n']);
    (!target.is_empty()).then_some(target)
}

/// `path.resolve(from, target)` for a gitfile's target, which may be relative.
pub fn resolve_against(from: &Path, target: &str) -> std::path::PathBuf {
    let candidate = Path::new(target);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        super::paths::normalize(&from.join(candidate))
    }
}
