#!/usr/bin/env bash
# Run the isolated Rust port's repeatable checks before publishing a pass.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"
usage() {
    cat <<'HELP'
Usage: bash tools/check_port.sh [--server-only] [--offline] [--skip-original-schema] [--with-original-runtime] [--fixture-only]

Requires Cargo (including rustfmt and Clippy), Python with websockets==16.0,
and the pinned tools/visual-requirements.txt. The original schema checks also
require Node and the original workspace packages, including contracts,
provider-acp-registry, and their effect dependency.
Pass --with-original-runtime to execute the unchanged TypeScript client
resolver and session factory (needs the original workspace dependencies).
Use --fixture-only for the targeted Rust scripted fixtures, loopback probes,
and optional headless native previews; it never starts the original runtime,
runs live/provider CLI suites, or needs Node. Use --server-only to skip GPUI.
A native run requires the system libraries used to link GPUI, but no display.

Use absolute CARGO_TARGET_DIR and T3_DESKTOP_TARGET_DIR to reuse server/desktop
build caches. This script uses disposable test state, never your T3 data.
HELP
}

run_desktop=1
original_runtime=0
fixture_only=0
cargo_extra=()
schema=(--verify-original-schema)
for arg in "$@"; do
    case "$arg" in
        --server-only) run_desktop=0 ;;
        --fixture-only) fixture_only=1 ;;
        --with-original-runtime) original_runtime=1 ;;
        --offline) cargo_extra+=(--offline) ;;
        --skip-original-schema) schema=() ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

server_target=${CARGO_TARGET_DIR:-"$ROOT/target"}
desktop_target=${T3_DESKTOP_TARGET_DIR:-"$ROOT/desktop/target"}
case "$server_target,$desktop_target" in
    /*,/*) ;;
    *) echo "Build-cache overrides must be absolute paths." >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR="$server_target"
if (( fixture_only )); then
    if (( original_runtime )); then
        echo '--fixture-only cannot be combined with --with-original-runtime.' >&2
        exit 2
    fi
    # Deliberately list the hermetic integration targets rather than running
    # a host-dependent all-targets discovery sweep.
    unset T3_NATIVE_DESKTOP_BOOTSTRAP T3_NATIVE_DESKTOP_READINESS_SECRET \
        T3_NATIVE_TEST_ACP_CHAT T3_NATIVE_TEST_PROVIDER_CATALOG T3_NATIVE_TEST_KEYBINDINGS
    cargo test --locked -p t3-native-server \
        --test orch_scripted_roundtrip --test orch_scripted_complete \
        --test orch_scripted_stop --test orch_project_run_completion_sqlite \
        --test orch_start_snapshot_sqlite --test orch_start_delivery_sqlite \
        --test orch_start_lease_guard --test orch_subscribe_shell \
        "${cargo_extra[@]}"
    cargo build --locked -p t3-native-server "${cargo_extra[@]}"
    python3 -m unittest discover -s tools -p 'test_preview_launcher.py'
    python3 tools/smoke_app_shell_fixture.py "$server_target/debug/t3-native-server"
    python3 tools/smoke_fixture_turn.py "$server_target/debug/t3-native-server"
    if (( run_desktop )); then
        CARGO_TARGET_DIR="$desktop_target" \
            cargo build --locked --manifest-path desktop/Cargo.toml "${cargo_extra[@]}"
        CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
            bash tools/run_preview.sh --headless --app --no-build
        CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
            bash tools/run_preview.sh --headless --no-build
    fi
    printf '%s\n' 'Targeted Rust fixtures passed; this does not verify live-provider or visual parity.'
    exit 0
fi
cargo fmt --all -- --check
cargo test --locked --workspace "${cargo_extra[@]}"
cargo clippy --locked --workspace --all-targets "${cargo_extra[@]}" -- -D warnings
cargo build --locked -p t3-native-server "${cargo_extra[@]}"
server="$server_target/debug/t3-native-server"
(
    disposable="$(mktemp -d)"
    trap 'rm -rf -- "$disposable"' EXIT
    "$server" --probe-mock-codex-turn --state-dir "$disposable/unused"
    "$server" --probe-mock-codex-interrupt --state-dir "$disposable/unused"
    if [[ -e "$disposable/unused" ]]; then
        echo 'Mock provider probe unexpectedly created server state.' >&2
        exit 1
    fi
)
if (( ${#schema[@]} )); then
    node tools/verify-acp-registry-settings.mjs
    node tools/verify-client-settings-patch.mjs
    node tools/verify-git-local-status.mjs
    node tools/verify-server-settings-fixture.mjs
fi
python3 tools/export_launch_fixture.py --check
python3 tools/inventory.py --check
python3 -m unittest discover -s tools -p 'test_*.py'
python3 tools/smoke_rpc.py "$server" "${schema[@]}"
python3 tools/smoke_web_startup.py "$server" "${schema[@]}"
if (( original_runtime )); then
    node tools/smoke_original_runtime.mjs "$server"
fi
python3 tools/smoke_fixture_turn.py "$server" "${schema[@]}"
python3 tools/smoke_thread_projection.py "$server" "${schema[@]}"
python3 tools/smoke_dormant_projection.py "$server" "${schema[@]}"
python3 tools/smoke_fixture_history.py "$server" "${schema[@]}"
python3 tools/smoke_fixture_shell.py "$server" "${schema[@]}"
python3 tools/smoke_shell_stream.py "$server" "${schema[@]}"
python3 tools/smoke_provider_catalog.py "$server" "${schema[@]}"
python3 tools/smoke_acp_search.py "$server" "${schema[@]}"
python3 tools/smoke_acp_drafts.py "$server"
if (( ! run_desktop )); then
    python3 tools/smoke_native_projects.py "$server"
    python3 tools/smoke_native_project_appearance.py "$server"
    python3 tools/smoke_native_composer_preferences.py "$server"
    python3 tools/smoke_native_composer_draft.py "$server"
    python3 tools/smoke_native_transcript_search.py "$server"
    python3 tools/smoke_native_thread_pins.py "$server"
    python3 tools/smoke_native_project_chat.py "$server"
    python3 tools/smoke_native_project_acp_drafts.py "$server"
fi
python3 tools/smoke_acp_chat.py "$server"
python3 tools/smoke_native_project_registry.py "$server"
python3 tools/smoke_original_thread_rename.py "$server" "${schema[@]}"
python3 tools/smoke_original_thread_archive.py "$server" "${schema[@]}"
python3 tools/smoke_original_thread_pins.py "$server" "${schema[@]}"
python3 tools/smoke_native_workspace_link.py "$server"
python3 tools/smoke_native_project_shell.py "$server" "${schema[@]}"
if (( ! run_desktop )); then
    python3 tools/smoke_native_project_runs.py "$server"
fi
python3 tools/smoke_keybinding_config.py "$server" "${schema[@]}"

if (( run_desktop )); then
    export CARGO_TARGET_DIR="$desktop_target"
    cargo fmt --manifest-path desktop/Cargo.toml -- --check
    cargo test --locked --manifest-path desktop/Cargo.toml "${cargo_extra[@]}"
    cargo clippy --locked --manifest-path desktop/Cargo.toml --all-targets "${cargo_extra[@]}" -- -D warnings
    cargo build --locked --manifest-path desktop/Cargo.toml "${cargo_extra[@]}"
    desktop="$desktop_target/debug/t3-native-desktop"
    default_appearance="$("$desktop" --check-appearance)"
    light_appearance="$("$desktop" --check-appearance --appearance light)"
    system_appearance="$("$desktop" --check-appearance --appearance system)"
    if [[ "$default_appearance" != 'Native appearance: dark' ||
          "$light_appearance" != 'Native appearance: light' ||
          "$system_appearance" != 'Native appearance: system' ]]; then
        echo 'Native appearance check did not report default dark, explicit light, and system.' >&2
        exit 1
    fi
    if "$desktop" --check-appearance --appearance invalid >/dev/null 2>&1; then
        echo 'Native appearance check accepted an invalid value.' >&2
        exit 1
    fi
    python3 tools/smoke_native_projects.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_project_appearance.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_composer_preferences.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_composer_draft.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_transcript_search.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_thread_pins.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_project_chat.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_project_acp_drafts.py "$server" --desktop "$desktop"
    python3 tools/smoke_native_project_runs.py "$server" --desktop "$desktop"
    CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
        bash tools/run_native_projects.sh --headless --appearance=system --no-build
    CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
        bash tools/run_native_projects.sh --headless --synthetic-chat --no-build
    python3 tools/smoke_native_thread.py "$server" "$desktop"
    python3 tools/smoke_thread_find.py "$server" "$desktop"
    if [[ -f tools/smoke_desktop_composer.py ]]; then
        python3 tools/smoke_desktop_composer.py "$server" "$desktop"
    fi
    python3 tools/smoke_desktop_live.py "$server" "$desktop"
    python3 tools/smoke_desktop_history.py "$server" "$desktop"
    python3 tools/smoke_desktop_sidebar.py "$server" "$desktop"
    python3 tools/smoke_desktop_files.py "$server" "$desktop"
    python3 tools/smoke_desktop_providers.py "$server" "$desktop"
    python3 tools/smoke_desktop_registry.py "$server" "$desktop"
    python3 tools/smoke_desktop_acp_drafts.py "$server" "$desktop"
    python3 tools/smoke_acp_chat.py "$server" --desktop "$desktop"
    CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
        bash tools/run_preview.sh --headless --appearance=system --no-build
    CARGO_TARGET_DIR="$server_target" T3_DESKTOP_TARGET_DIR="$desktop_target" \
        bash tools/run_preview.sh --headless --read-only --appearance=light --no-build
fi

if [[ "$(uname -s)" == Linux ]] && [[ -x /usr/bin/git ]]; then
    python3 tools/smoke_generated_git_status.py "$server"
    if (( run_desktop )); then
        python3 tools/smoke_approved_git_compare.py "$server" --desktop "$desktop"
    else
        python3 tools/smoke_approved_git_compare.py "$server"
    fi
    if (( run_desktop )); then
        python3 tools/smoke_linked_git_index.py "$server" --desktop "$desktop"
        python3 tools/smoke_linked_git_head.py "$server" --desktop "$desktop"
    else
        python3 tools/smoke_linked_git_index.py "$server"
        python3 tools/smoke_linked_git_head.py "$server"
    fi
fi

if [[ "$(uname -s)" == Linux ]]; then
    workspace_smoke=("$server")
    if (( run_desktop )); then
        workspace_smoke+=("$desktop")
    fi
    python3 tools/smoke_local_workspace.py "${workspace_smoke[@]}"
    if (( run_desktop )); then
        python3 tools/smoke_approved_files_chat.py "$server" "$desktop"
        python3 tools/smoke_native_project_files.py "$server" "$desktop"
    fi
fi

echo 'Rust port checks passed. This does not measure visual parity.'
