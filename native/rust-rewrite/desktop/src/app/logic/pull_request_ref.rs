//! What the branch picker treats as a pull request reference, after `parsePullRequestReference`
//! in `packages/client-runtime/src/pullRequestLinkInput.ts`. Only the GitHub and GitLab
//! definitions are ported: a pull request URL, `gh pr checkout <ref>`, `glab mr checkout <ref>`,
//! and a number with an optional `#`.

fn strip_command<'a>(input: &'a str, words: [&str; 3]) -> Option<&'a str> {
    let mut rest = input;
    for word in words {
        let head = rest.get(..word.len())?;
        if !head.eq_ignore_ascii_case(word) {
            return None;
        }
        let tail = &rest[word.len()..];
        if !tail.starts_with(char::is_whitespace) {
            return None;
        }
        rest = tail.trim_start();
    }
    let argument = rest.trim();
    (!argument.is_empty()).then_some(argument)
}

fn digits(text: &str) -> Option<&str> {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    (end > 0).then(|| &text[..end])
}

fn ends_cleanly(after: &str) -> bool {
    after.is_empty() || after.starts_with(['/', '?', '#'])
}

fn url_path(input: &str) -> Option<&str> {
    let rest = input
        .get(..8)
        .filter(|head| head.eq_ignore_ascii_case("https://"))
        .map(|_| &input[8..])
        .or_else(|| {
            input
                .get(..7)
                .filter(|head| head.eq_ignore_ascii_case("http://"))
                .map(|_| &input[7..])
        })?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    (!host.is_empty() && !host.contains(['?', '#']) && !host.chars().any(char::is_whitespace))
        .then(|| &rest[slash..])
}

fn is_github_pull(input: &str) -> bool {
    let Some(path) = url_path(input) else { return false };
    let segments: Vec<&str> = path.trim_start_matches('/').splitn(4, '/').collect();
    if segments.len() < 4 || segments[0].is_empty() || segments[1].is_empty() {
        return false;
    }
    if segments[0].contains(char::is_whitespace) || segments[1].contains(char::is_whitespace) {
        return false;
    }
    let (kind, rest) = (segments[2], segments[3]);
    kind == "pull" && digits(rest).is_some_and(|number| ends_cleanly(&rest[number.len()..]))
}

fn is_gitlab_merge_request(input: &str) -> bool {
    let Some(path) = url_path(input) else { return false };
    let Some(split) = path.find("/-/merge_requests/") else { return false };
    let project = path[..split].trim_start_matches('/');
    let segments: Vec<&str> = project.split('/').collect();
    if segments.len() < 2 || segments.iter().any(|part| part.is_empty() || part.contains(['?', '#'])) {
        return false;
    }
    let rest = &path[split + "/-/merge_requests/".len()..];
    digits(rest).is_some_and(|number| ends_cleanly(&rest[number.len()..]))
}

/// The reference to hand `git.preparePullRequestThread`, or `None` when the text is no reference.
pub(crate) fn parse_reference(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = strip_command(trimmed, ["gh", "pr", "checkout"])
        .or_else(|| strip_command(trimmed, ["glab", "mr", "checkout"]))
        .unwrap_or(trimmed);
    if is_github_pull(normalized) || is_gitlab_merge_request(normalized) {
        return Some(normalized.to_owned());
    }
    let number = normalized.strip_prefix('#').unwrap_or(normalized);
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then(|| number.to_owned())
}

#[cfg(test)]
mod tests {
    use super::parse_reference;

    #[test]
    fn numbers_with_or_without_a_hash_are_references() {
        assert_eq!(parse_reference("123").as_deref(), Some("123"));
        assert_eq!(parse_reference(" #45 ").as_deref(), Some("45"));
        assert_eq!(parse_reference("#"), None);
        assert_eq!(parse_reference("12a"), None);
        assert_eq!(parse_reference(""), None);
        assert_eq!(parse_reference("feature/x"), None);
    }

    #[test]
    fn github_and_gitlab_urls_pass_through() {
        for url in [
            "https://github.com/acme/app/pull/9",
            "http://ghe.example.com/acme/app/pull/9/files",
            "https://github.com/acme/app/pull/9?diff=split",
            "https://gitlab.com/group/sub/app/-/merge_requests/12",
            "https://gitlab.com/acme/app/-/merge_requests/12#note_1",
        ] {
            assert_eq!(parse_reference(url).as_deref(), Some(url), "{url}");
        }
        for url in [
            "https://github.com/acme/app/issues/9",
            "https://github.com/acme/pull/9",
            "https://github.com/acme/app/pull/9x",
            "https://gitlab.com/app/-/merge_requests/12",
            "github.com/acme/app/pull/9",
        ] {
            assert_eq!(parse_reference(url), None, "{url}");
        }
    }

    #[test]
    fn checkout_commands_yield_their_argument() {
        assert_eq!(parse_reference("gh pr checkout 77").as_deref(), Some("77"));
        assert_eq!(parse_reference("GH  PR  CHECKOUT #77").as_deref(), Some("77"));
        assert_eq!(
            parse_reference("gh pr checkout https://github.com/acme/app/pull/9").as_deref(),
            Some("https://github.com/acme/app/pull/9")
        );
        assert_eq!(parse_reference("glab mr checkout 5").as_deref(), Some("5"));
        assert_eq!(parse_reference("gh pr checkout"), None);
        assert_eq!(parse_reference("gh pr checkout feature"), None);
    }
}
