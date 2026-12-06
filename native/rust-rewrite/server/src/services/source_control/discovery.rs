//! `server.discoverSourceControl`: which version control systems and which
//! forges this machine can reach, and who each forge thinks the server is.
//!
//! Each probe is the original's: a tool that is not on PATH is never spawned, a
//! tool that is answers its version arguments, and a forge's sign-in is read
//! from its own CLI. GitHub's auth is ported in full (`gh auth status --json
//! hosts`, the token precedence of Settings over the app sign-in over
//! `GH_TOKEN`, and the `user` read that proves whichever token wins). Every
//! other forge is probed for its version only and reports an unknown sign-in.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::github;
use super::gitlab;
use super::hosts::{self, APP_NAME, GITHUB, PUBLIC_GITHUB_HOST};
use super::transport::{self, ToolFailure};
use crate::services::ServiceContext;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `az --version` takes seconds, so the original gives it its own budget.
const AZURE_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_MAX_OUTPUT: usize = 8_000;

struct Probe {
    kind: &'static str,
    label: &'static str,
    /// Empty for a driver that reaches its API directly and has no CLI.
    executable: &'static str,
    version_args: &'static [&'static str],
    install_hint: &'static str,
}

/// `VCS_PROBES`, in the original's order, with `implemented` as it reports it.
const VCS_PROBES: [(Probe, bool); 2] = [
    (
        Probe {
            kind: "git",
            label: "Git",
            executable: "git",
            version_args: &["--version"],
            install_hint: "Install Git from https://git-scm.com/downloads or with your package manager.",
        },
        true,
    ),
    (
        Probe {
            kind: "jj",
            label: "Jujutsu",
            executable: "jj",
            version_args: &["--version"],
            install_hint: "Install Jujutsu with `brew install jj` or from https://github.com/jj-vcs/jj.",
        },
        false,
    ),
];

/// Every forge driver, in `BUILT_IN_SOURCE_CONTROL_DRIVER_LIST` order.
const FORGE_PROBES: [Probe; 9] = [
    Probe {
        kind: GITHUB,
        label: "GitHub",
        executable: "gh",
        version_args: &["--version"],
        install_hint: "Install the GitHub command-line tool (`gh`) via https://cli.github.com/ or your package manager (for example `brew install gh`).",
    },
    Probe {
        kind: "cursor-origin",
        label: "Cursor Origin",
        executable: "origin",
        version_args: &["--version"],
        install_hint: "Install the Origin CLI with `curl -fsSL https://downloads.cursor.com/origin/install.sh | sh`, then run `origin auth login`.",
    },
    Probe {
        kind: "gitlab",
        label: "GitLab",
        executable: "glab",
        version_args: &["--version"],
        install_hint: "Install the GitLab command-line tool (`glab`) from https://gitlab.com/gitlab-org/cli or your package manager (for example `brew install glab`).",
    },
    Probe {
        kind: "gitcafe",
        label: "GitCafe",
        executable: "cafe",
        version_args: &["--version"],
        install_hint: "Install the GitCafe CLI with `bun install -g @gitcafe/cli`, then run `cafe auth login --host https://gitcafe.com/api`, save a token in Settings, or set CAFE_TOKEN on the server.",
    },
    Probe {
        kind: "tanstack-source",
        label: "TanStack Source",
        executable: "src",
        version_args: &["--version"],
        install_hint: "Install the TanStack Source CLI with `curl -fsSL https://source.tanstack.com/install | sh`, then run `src auth login --web --hostname source.tanstack.com`, save a token in Settings, or set SRC_TOKEN on the server.",
    },
    Probe {
        kind: "forgejo",
        label: "Forgejo / Gitea",
        executable: "gt",
        // Graphite's CLI is also `gt`; it answers `--version` but rejects
        // `version`, so a `gt` that fails this probe is not Forgejo's.
        version_args: &["version"],
        install_hint: "Install `fj` 0.6 or later from https://codeberg.org/forgejo-contrib/forgejo-cli and run `fj --host <server-url> auth add-token`, or install `gt` 2.0 or later from https://gitea.com/gitea/cli and run `gt auth login --host <server-url>` for each Forgejo or Gitea server.",
    },
    Probe {
        kind: "bitbucket-server",
        label: "Bitbucket Data Center",
        executable: "",
        version_args: &[],
        install_hint: "Add a Bitbucket Data Center host and token in Settings → Source Control.",
    },
    Probe {
        kind: "bitbucket",
        label: "Bitbucket",
        executable: "",
        version_args: &[],
        install_hint: "Add a Bitbucket token in Settings → Source control & issues.",
    },
    Probe {
        kind: "azure-devops",
        label: "Azure DevOps",
        executable: "az",
        version_args: &["--version"],
        install_hint: "Install the Azure command-line tools (`az`), then enable Azure DevOps support with `az extension add --name azure-devops`.",
    },
];

/// `Schema.Option`, as the wire encodes it.
pub fn option(value: Option<&str>) -> Value {
    match value.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => json!({ "_tag": "Some", "value": text }),
        None => json!({ "_tag": "None" }),
    }
}

/// `providerAuth`: a blank field is `Option.none`.
pub fn provider_auth(
    status: &str,
    account: Option<&str>,
    host: Option<&str>,
    detail: Option<&str>,
) -> Value {
    json!({
        "status": status,
        "account": option(account),
        "host": option(host),
        "detail": option(detail),
    })
}

pub fn unknown_auth(detail: Option<&str>) -> Value {
    provider_auth("unknown", None, None, detail)
}

/// What a version probe found.
struct Probed {
    status: &'static str,
    version: Option<String>,
    install_hint: String,
    detail: Option<String>,
}

/// `probeFailureHint`: an installed CLI whose version probe failed needs a
/// repair, not install advice.
fn probe_failure_hint(probe: &Probe, outcome: &str) -> String {
    let command = std::iter::once(probe.executable)
        .chain(probe.version_args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "`{command}` {outcome}. Check the `{}` that the server's PATH resolves.",
        probe.executable
    )
}

async fn probe_version(probe: &Probe, cwd: &Path) -> Probed {
    let missing = |detail: Option<String>, hint: Option<String>| Probed {
        status: "missing",
        version: None,
        install_hint: hint.unwrap_or_else(|| probe.install_hint.to_owned()),
        detail,
    };
    if transport::on_path(probe.executable).is_none() {
        return missing(None, None);
    }
    let timeout = if probe.executable == "az" {
        AZURE_PROBE_TIMEOUT
    } else {
        PROBE_TIMEOUT
    };
    match transport::tool(probe.executable, probe.version_args.iter().copied())
        .cwd(cwd)
        .timeout(timeout)
        .max_output(PROBE_MAX_OUTPUT)
        .run()
        .await
    {
        Err(ToolFailure::Timeout { .. }) => missing(
            Some(format!("{} did not answer in time.", probe.executable)),
            Some(probe_failure_hint(
                probe,
                &format!("timed out after {}ms", timeout.as_millis()),
            )),
        ),
        Err(failure) => missing(
            Some(failure.detail()),
            Some(probe_failure_hint(probe, "failed")),
        ),
        Ok(output) if output.code != Some(0) => missing(
            transport::first_non_empty_line(&output.stderr),
            Some(probe_failure_hint(
                probe,
                &match output.code {
                    Some(code) => format!("exited with status {code}"),
                    None => "failed".to_owned(),
                },
            )),
        ),
        Ok(output) => Probed {
            status: "available",
            version: transport::first_non_empty_line(&output.text())
                .or_else(|| transport::first_non_empty_line(&output.stderr)),
            install_hint: probe.install_hint.to_owned(),
            detail: None,
        },
    }
}

fn forge_item(probe: &Probe, probed: &Probed, auth: Value, app_sign_in: bool) -> Value {
    let mut item = json!({
        "kind": probe.kind,
        "label": probe.label,
        "status": probed.status,
        "version": option(probed.version.as_deref()),
        "installHint": probed.install_hint,
        "detail": option(probed.detail.as_deref()),
        "auth": auth,
    });
    if !probe.executable.is_empty() {
        item["executable"] = json!(probe.executable);
    }
    if app_sign_in {
        item["appSignIn"] = json!(true);
    }
    item
}

/// GitHub's own discovery, which reads further than its CLI's status: a token
/// saved in Settings, the app sign-in and `GH_TOKEN` each outrank `gh auth
/// login`, so whichever wins is proved against the API before it is reported.
async fn github_item(ctx: &ServiceContext, probe: &Probe, probed: &Probed) -> Value {
    let app_sign_in = hosts::app_sign_in_enabled();
    let settings = hosts::host_settings(&ctx.state_dir, GITHUB);
    let cli_auth = if probed.status == "available" {
        github::cli_auth(&ctx.workspace_root, &settings).await
    } else {
        unknown_auth(Some(&probed.install_hint))
    };
    if probed.status != "available" {
        return forge_item(probe, probed, cli_auth, app_sign_in);
    }
    let saved_token = settings.token(PUBLIC_GITHUB_HOST).is_some();
    let signed_in =
        app_sign_in && !saved_token && hosts::has_app_session(&ctx.state_dir, PUBLIC_GITHUB_HOST);
    let variable = hosts::environment_token_variable();
    let source = if saved_token {
        Some("the token saved in Settings".to_owned())
    } else if signed_in {
        Some(format!("the {APP_NAME} sign-in"))
    } else {
        variable.map(str::to_owned)
    };
    let Some(source) = source else {
        return forge_item(probe, probed, cli_auth, app_sign_in);
    };
    if !settings.enabled(PUBLIC_GITHUB_HOST) {
        return forge_item(probe, probed, cli_auth, app_sign_in);
    }
    let accounts = cli_auth.get("accounts").cloned();
    let viewer = github::viewer_login(PUBLIC_GITHUB_HOST).await;
    let auth = match viewer {
        Ok(login) => {
            let detail = if saved_token {
                "Using the token saved in Settings; it overrides GH_TOKEN and the gh login."
                    .to_owned()
            } else if signed_in {
                format!("Signed in with {APP_NAME}.")
            } else {
                format!(
                    "Using {source} from the server environment; it overrides the account chosen in Settings."
                )
            };
            provider_auth(
                "authenticated",
                Some(&login),
                Some(PUBLIC_GITHUB_HOST),
                Some(&detail),
            )
        }
        Err(github::ViewerRefusal::Unreadable(message)) => {
            let named = if saved_token || signed_in {
                source.clone()
            } else {
                format!("the token in {source}")
            };
            provider_auth(
                "unknown",
                None,
                Some(PUBLIC_GITHUB_HOST),
                Some(&format!("Could not check {named}: {message}")),
            )
        }
        Err(github::ViewerRefusal::Refused) => {
            let detail = if saved_token {
                "GitHub refused the token saved in Settings. Replace or remove it in Settings → Source control & issues.".to_owned()
            } else if signed_in {
                format!(
                    "GitHub refused the {APP_NAME} sign-in. Sign in again in Settings → Source control & issues."
                )
            } else {
                format!(
                    "GitHub refused the token in {source}. Replace it, or unset it to use `gh auth login`."
                )
            };
            provider_auth(
                "unauthenticated",
                None,
                Some(PUBLIC_GITHUB_HOST),
                Some(&detail),
            )
        }
    };
    let mut auth = auth;
    if let (Some(accounts), Value::Object(fields)) = (accounts, &mut auth) {
        fields.insert("accounts".into(), accounts);
    }
    forge_item(probe, probed, auth, app_sign_in)
}

pub async fn discover(ctx: &ServiceContext) -> Value {
    let cwd = ctx.workspace_root.as_path();
    let mut systems = Vec::new();
    for (probe, implemented) in &VCS_PROBES {
        let probed = probe_version(probe, cwd).await;
        systems.push(json!({
            "kind": probe.kind,
            "implemented": implemented,
            "label": probe.label,
            "executable": probe.executable,
            "status": probed.status,
            "version": option(probed.version.as_deref()),
            "installHint": probed.install_hint,
            "detail": option(probed.detail.as_deref()),
        }));
    }

    let mut providers = Vec::new();
    for probe in &FORGE_PROBES {
        if probe.executable.is_empty() {
            // An API-only driver has no tool to probe. The original reads its
            // saved host and token here; this port reports an unknown sign-in.
            let probed = Probed {
                status: "available",
                version: None,
                install_hint: probe.install_hint.to_owned(),
                detail: None,
            };
            // Each module picks its driver by provider: the two Bitbucket drivers probe their
            // own API, and every other API-only driver reports an unknown sign-in.
            let auth = match super::bitbucket::probe_auth(ctx, probe.kind).await {
                Some(auth) => auth,
                None => unknown_auth(None),
            };
            providers.push(forge_item(probe, &probed, auth, false));
            continue;
        }
        let probed = probe_version(probe, cwd).await;
        if probe.kind == GITHUB {
            providers.push(github_item(ctx, probe, &probed).await);
            continue;
        }
        // Driver choice by provider: a forge with a driver reads its own sign-in.
        if probe.kind == gitlab::KIND && probed.status == "available" {
            providers.push(forge_item(probe, &probed, gitlab::cli_auth().await, false));
            continue;
        }
        // Only GitHub's sign-in is read here; another forge's installed CLI
        // reports an unknown one, and a missing one carries its install hint.
        let auth = if probed.status == "available" {
            unknown_auth(None)
        } else {
            unknown_auth(Some(&probed.install_hint))
        };
        providers.push(forge_item(probe, &probed, auth, false));
    }

    json!({
        "versionControlSystems": systems,
        "sourceControlProviders": providers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_an_absent_option_as_none() {
        assert_eq!(option(None), json!({ "_tag": "None" }));
        assert_eq!(option(Some("  ")), json!({ "_tag": "None" }));
        assert_eq!(
            option(Some(" git 2.0 ")),
            json!({ "_tag": "Some", "value": "git 2.0" })
        );
    }

    #[test]
    fn names_the_command_in_a_repair_hint() {
        let hint = probe_failure_hint(&FORGE_PROBES[0], "timed out after 5000ms");
        assert!(hint.starts_with("`gh --version` timed out after 5000ms."));
        assert!(hint.contains("the server's PATH resolves"));
    }

    #[test]
    fn lists_every_driver_the_original_registers() {
        let kinds: Vec<&str> = FORGE_PROBES.iter().map(|probe| probe.kind).collect();
        assert_eq!(
            kinds,
            vec![
                "github",
                "cursor-origin",
                "gitlab",
                "gitcafe",
                "tanstack-source",
                "forgejo",
                "bitbucket-server",
                "bitbucket",
                "azure-devops",
            ]
        );
    }
}
