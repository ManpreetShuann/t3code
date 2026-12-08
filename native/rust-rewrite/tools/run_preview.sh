#!/usr/bin/env bash
# Start this branch's disposable T3 desktop demo; never point at real T3 data.
set +x
set -euo pipefail

usage() {
    cat <<'HELP'
Usage: bash tools/run_preview.sh [--headless] [--app [--app-screen=ID] | --original-chat | --original-reopen | --selected-two | --selected-two-stop | --archive-save=/absolute/path | --archive-save-two=/absolute/path | --archive-open=/absolute/path] [--read-only] [--appearance=dark|light|system] [--offline] [--no-build]
  --headless  Check the desktop client (or --app read probes) without a window.
  --app       Open the native app shell on a read-only disposable fixture.
  --original-chat Choose a title and start the original-event Rust chat (Linux, simulated ACP).
  --original-reopen Send once and reopen its saved reply in a separate window (Linux, simulated ACP).
  --selected-two Open a selected disposable thread for two simulated turns, or run its headless check (Linux).
  --selected-two-stop Open the selected preview with Stop on its second simulated turn (Linux).
  --archive-save=/absolute/path Save one completed original-event preview to a new private directory (Linux).
  --archive-save-two=/absolute/path Save two generated, completed preview turns (Linux, --headless required).
  --archive-open=/absolute/path Open a saved preview offline without starting a server (Linux).
  --app-screen=ID Start on a registered shell screen (implies --app).
  --read-only Browse the sample thread and Providers without test writes.
  --appearance=dark|light|system Select the native theme (default: dark).
  --offline   Build using dependencies already in the local Cargo cache.
  --no-build  Use already-built debug binaries from this same checkout.
See PREVIEW.md for prerequisites and preview limitations.
HELP
}

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
cargo_extra=()
build=1
headless=0
read_only=0
app=0
app_screen=
original_mode=
archive_dir=
appearance_args=()
for arg in "$@"; do
    case "$arg" in
        --headless) headless=1 ;;
        --read-only) read_only=1 ;;
        --app) app=1 ;;
        --original-chat|--original-reopen|--selected-two|--selected-two-stop)
            if [[ -n "$original_mode" && "$original_mode" != "$arg" ]]; then
                printf '%s\n' 'Choose one original chat preview mode.' >&2
                exit 2
            fi
            original_mode="$arg" ;;
        --archive-save=*|--archive-save-two=*|--archive-open=*)
            if [[ -n "$original_mode" ]]; then
                printf '%s\n' 'Choose one original chat preview mode.' >&2
                exit 2
            fi
            original_mode="${arg%%=*}"
            archive_dir="${arg#*=}"
            if [[ "$archive_dir" != /* ]]; then
                printf '%s\n' 'The preview archive directory must be an absolute path.' >&2
                exit 2
            fi ;;
        --app-screen=*)
            app=1
            app_screen="${arg#*=}"
            if [[ ! "$app_screen" =~ ^[a-z][a-z0-9-]{0,63}$ ]]; then
                printf '%s\n' 'App screen must be a registered lowercase screen ID.' >&2
                exit 2
            fi ;;
        --appearance=dark|--appearance=light|--appearance=system)
            appearance_args=(--appearance "${arg#*=}") ;;
        --appearance=*)
            echo 'Appearance must be dark, light, or system.' >&2
            exit 2 ;;
        --offline) cargo_extra+=(--offline) ;;
        --no-build) build=0 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

if [[ -n "$original_mode" ]] && { (( app || read_only )) || (( ${#appearance_args[@]} )); }; then
    printf '%s\n' 'Original chat preview modes cannot be combined with --app, --read-only or --appearance.' >&2
    exit 2
fi

if [[ "$original_mode" == --archive-save-two ]] && (( ! headless )); then
    printf '%s\n' 'Saving two generated preview turns requires --headless.' >&2
    exit 2
fi

case "$(uname -s)" in
    Linux)
        if (( ! headless )) && [[ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
            printf '%s\n' 'No Linux desktop session found. Open a desktop terminal or pass --headless.' >&2
            exit 2
        fi ;;
    Darwin)
        if [[ -n "$original_mode" ]]; then
            printf '%s\n' 'The original chat preview modes are Linux only.' >&2
            exit 2
        fi ;;
    *) printf '%s\n' 'The preview launcher supports Linux and macOS only.' >&2; exit 2 ;;
esac

server_target="${CARGO_TARGET_DIR:-"$root/target"}"
desktop_target="${T3_DESKTOP_TARGET_DIR:-"$root/desktop/target"}"
if [[ "$server_target" != /* || "$desktop_target" != /* ]]; then
    printf '%s\n' 'If set, CARGO_TARGET_DIR and T3_DESKTOP_TARGET_DIR must be absolute paths.' >&2
    exit 2
fi
if [[ -n "$original_mode" ]]; then
    case "$(uname -m)" in
        x86_64|aarch64) ;;
        *) printf '%s\n' 'The original chat preview requires Linux x86_64 or aarch64.' >&2; exit 2 ;;
    esac
    if [[ "$original_mode" == --selected-two || "$original_mode" == --selected-two-stop ]]; then
        example=selected_bound_acp_desktop
    else
        example=two_slot_stoppable_bound_acp_desktop
    fi
    if (( build )); then
        CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server --example "$example" ${cargo_extra[@]+"${cargo_extra[@]}"}
        CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml ${cargo_extra[@]+"${cargo_extra[@]}"}
    fi
    desktop="$desktop_target/debug/t3-native-desktop"
    supervisor="$server_target/debug/examples/$example"
    if [[ ! -x "$desktop" || ! -x "$supervisor" ]]; then
        printf '%s\n' 'Original preview binaries were not found. Try starting without --no-build.' >&2
        exit 1
    fi
    case "$original_mode" in
        --original-reopen)
            mode=--original-thread-reopen
            if (( headless )); then mode=--headless-original-thread-history; fi ;;
        --original-chat)
            mode=--pick-new-thread
            if (( headless )); then mode=--headless-original-thread-two; fi ;;
        --selected-two)
            mode=--window-two
            if (( headless )); then mode=--headless-two; fi ;;
        --selected-two-stop)
            mode=--window-second-stop
            if (( headless )); then mode=--headless-second-stop; fi ;;
        --archive-save)
            mode=--save-original-transcript
            if (( headless )); then mode=--headless-save-original-transcript; fi ;;
        --archive-save-two)
            mode=--headless-save-original-transcript-two ;;
        --archive-open)
            mode=--open-original-transcript
            if (( headless )); then mode=--headless-open-original-transcript; fi ;;
    esac
    desktop="$(realpath -- "$desktop")"
    if [[ -n "$archive_dir" ]]; then
        if [[ "$original_mode" == --archive-open ]]; then
            printf '%s\n' 'T3 archived preview: offline, read-only synthetic transcript.'
        else
            printf '%s\n' 'T3 original chat preview: saves only the completed simulated conversation.'
        fi
        exec "$supervisor" "$mode" "$archive_dir" "$desktop"
    fi
    if [[ "$original_mode" == --selected-two || "$original_mode" == --selected-two-stop ]]; then
        printf '%s\n' 'T3 selected thread preview: simulated ACP only. No login or existing workspaces.'
    else
        printf '%s\n' 'T3 original chat preview: simulated ACP only. No login or existing workspaces.'
    fi
    exec "$supervisor" "$mode" "$desktop"
fi

if (( build )); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server ${cargo_extra[@]+"${cargo_extra[@]}"}
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml ${cargo_extra[@]+"${cargo_extra[@]}"}
fi
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x "$server" || ! -x "$desktop" ]]; then
    printf '%s\n' 'Preview binaries were not found. Try starting without --no-build.' >&2
    exit 1
fi

umask 077
scratch="$(mktemp -d "${TMPDIR:-/tmp}/t3-native-preview.XXXXXXXX")"
server_pid=
desktop_pid=
stop_child() {
    local pid=$1 i
    [[ -n "$pid" ]] || return 0
    kill -TERM "$pid" 2>/dev/null || true
    # Allow graceful shutdown, but don't wait forever on an open local socket.
    for (( i=0; i<30; i++ )); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    kill -KILL "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
cleanup() {
    local status=$?
    trap - EXIT
    trap '' INT TERM HUP
    stop_child "$desktop_pid"
    stop_child "$server_pid"
    rm -rf -- "$scratch"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

unset T3_NATIVE_DESKTOP_READINESS_SECRET T3_NATIVE_TEST_KEYBINDINGS \
    T3_NATIVE_TEST_ACP_CHAT T3_NATIVE_TEST_PROVIDER_CATALOG
T3_NATIVE_DESKTOP_BOOTSTRAP="$(openssl rand -hex 32)"
[[ "$T3_NATIVE_DESKTOP_BOOTSTRAP" =~ ^[0-9a-f]{64}$ ]]
export T3_NATIVE_DESKTOP_BOOTSTRAP

server_args=(--test-thread-fixture)
preview_label='T3 native preview: read-only sample thread and registry.'
if (( app )); then
    # Reuse the constrained read-only test server, not the workspace-services
    # lane. No native project, local file inspection, or send/draft enables.
    desktop_args=(--app --app-fixture)
    if (( headless )); then desktop_args+=(--check-app); fi
    if [[ -n "$app_screen" ]]; then desktop_args+=(--app-screen "$app_screen"); fi
    preview_label='T3 native app shell: read-only disposable server. Screen controls may change local window state.'
elif (( read_only )); then
    if (( headless )); then
        desktop_args=(--print-test-thread)
    else
        desktop_args=(--test-thread)
    fi
else
    export T3_NATIVE_TEST_ACP_CHAT=1
    server_args+=(--test-turn-submit --test-acp-drafts)
    preview_label='T3 native preview: synthetic ACP only. No accounts or real project data.'
    if (( headless )); then
        desktop_args=(--check-test-acp-chat)
    else
        desktop_args=(--test-thread --test-acp-chat)
    fi
fi

# Let the OS choose a free loopback port atomically. Read only the address
# printed by this server, in its private log; a preexisting listener can't pass.
T3_NATIVE_TEST_PROVIDER_CATALOG=1 \
    "$server" --listen 127.0.0.1:0 --state-dir "$scratch/state" "${server_args[@]}" \
    >"$scratch/server.log" 2>&1 &
server_pid=$!
addr=
for (( i=0; i<100; i++ )); do
    addr="$(sed -nE 's/^Listening on http:\/\/(127\.0\.0\.1:[1-9][0-9]{0,4}) \(Rust preview, loopback only\)$/\1/p' "$scratch/server.log")"
    [[ -z "$addr" ]] || break
    kill -0 "$server_pid" 2>/dev/null || break
    sleep 0.1
done
if [[ -z "$addr" ]]; then
    printf '%s\n' 'The disposable Rust server did not start.' >&2
    cat "$scratch/server.log" >&2
    exit 1
fi

printf '%s\n' "$preview_label"
"$desktop" --server "$addr" "${desktop_args[@]}" ${appearance_args[@]+"${appearance_args[@]}"} &
desktop_pid=$!
status=0
wait "$desktop_pid" || status=$?
desktop_pid=
exit "$status"
