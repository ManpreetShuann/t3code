//! The family's two tagged errors, as `packages/contracts/src/pullRequest.ts` declares them.

use serde_json::{Value, json};

/// What the GitHub provider names as its requirement, word for word from
/// `GitHubPullRequestProvider.UNAVAILABLE_REQUIREMENT`.
pub const GITHUB_MISSING_REQUIREMENT: &str = "No GitHub credential on the server. Set GH_TOKEN, or install the GitHub CLI (https://cli.github.com/) and run `gh auth login`.";
pub const GITHUB_UNAUTHENTICATED_REQUIREMENT: &str = "GitHub has no working credential for this host. Run `gh auth login`, or check the account and hosts in Settings → Source control & issues.";

fn unavailable(reason: &str) -> Value {
    json!({ "_tag": "PullRequestUnavailableError", "reason": reason })
}

/// `PullRequestUnavailableError({ reason: "provider-unsupported" })`.
pub fn provider_unsupported() -> Value {
    unavailable("provider-unsupported")
}

/// `{ reason: "repository-without-project", host }`, which GitHub reports because it reads a
/// public host through any checkout on it rather than through one repository's own.
pub fn repository_without_project(host: &str) -> Value {
    let mut error = unavailable("repository-without-project");
    error["host"] = json!(host);
    error
}

/// No credential at all: the provider's `missing-tool` failure.
pub fn credential_missing() -> Value {
    let mut error = unavailable("cli-missing");
    error["provider"] = json!("github");
    error["requirement"] = json!(GITHUB_MISSING_REQUIREMENT);
    error
}

/// A credential the host refused, or none for the account Settings names.
pub fn credential_unauthenticated() -> Value {
    let mut error = unavailable("cli-unauthenticated");
    error["provider"] = json!("github");
    error["requirement"] = json!(GITHUB_UNAUTHENTICATED_REQUIREMENT);
    error
}

/// `PullRequestOperationError`, the failure of one named operation.
pub fn operation(operation: &str, detail: impl Into<String>) -> Value {
    json!({
        "_tag": "PullRequestOperationError",
        "operation": operation,
        "detail": detail.into(),
    })
}

/// The same with `reason: "not-found"`, which the client shows as a gone change request.
pub fn not_found(operation: &str, detail: impl Into<String>) -> Value {
    let mut error = self::operation(operation, detail);
    error["reason"] = json!("not-found");
    error
}

/// A payload that does not decode. The original's RPC layer answers a decode failure before the
/// handler runs; this port reports it as the method's own operation error, so a client still sees
/// which read refused and why.
pub fn invalid_payload(operation: &str, detail: impl Into<String>) -> Value {
    self::operation(operation, detail)
}

/// `GitManagerServiceError`'s `GitManagerError` member, which the three `git.*` methods use.
pub fn git_manager(operation: &str, cwd: &str, detail: impl Into<String>) -> Value {
    json!({
        "_tag": "GitManagerError",
        "operation": operation,
        "cwd": cwd,
        "detail": detail.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unavailable_error_carries_only_the_keys_the_schema_knows() {
        let error = credential_missing();
        let fields = error.as_object().expect("object");
        assert_eq!(fields["_tag"], json!("PullRequestUnavailableError"));
        assert_eq!(fields["reason"], json!("cli-missing"));
        assert_eq!(fields.len(), 4);
    }

    #[test]
    fn a_not_found_operation_error_names_its_reason() {
        let error = not_found("detail", "Gone.");
        assert_eq!(error["reason"], json!("not-found"));
        assert_eq!(error["operation"], json!("detail"));
    }
}
