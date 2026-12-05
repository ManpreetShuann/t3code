#!/usr/bin/env bash
# Start the native metadata preview without touching existing T3 files.
set +x
set -euo pipefail
umask 077

usage() {
    cat <<'HELP'
Usage: bash tools/run_native_projects.sh [--headless] [--synthetic-chat] [--no-build] [--offline] [--appearance=dark|light|system] [--state-dir /absolute/private/directory]
Without --state-dir, metadata is disposable. Use a dedicated existing
private directory to keep it. Do not point this at existing T3 data.
No project directories or providers are opened. --synthetic-chat sends
plain text to an in-memory test peer, with local transcript storage.
--headless --synthetic-chat exercises generated sends, permission choices
and Stop in disposable state. With --state-dir, headless remains read-only.
HELP
}

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
state=
build=1
mode=--native-projects
appearance_args=()
cargo_extra=()
server_args=()
synthetic_chat=0
while (($#)); do
    case "$1" in
        --headless) mode=--check-native-projects ;;
        --synthetic-chat) synthetic_chat=1; server_args=(--enable-synthetic-project-chat) ;;
        --no-build) build=0 ;;
        --offline) cargo_extra=(--offline) ;;
        --appearance=dark|--appearance=light|--appearance=system)
            appearance_args=(--appearance "${1#*=}") ;;
        --state-dir)
            if (($# < 2)) || [[ "$2" != /* || -n "$state" ]]; then usage >&2; exit 2; fi
            state="$2"
            shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done

case "$(uname -s)" in
    Linux)
        if [[ $mode == --native-projects && -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
            echo 'No Linux desktop session found. Open a desktop terminal or pass --headless.' >&2
            exit 2
        fi ;;
    Darwin) ;;
    *) echo 'The native project preview launcher supports Linux and macOS only.' >&2; exit 2 ;;
esac

unset T3_NATIVE_DESKTOP_BOOTSTRAP T3_NATIVE_DESKTOP_READINESS_SECRET     T3_NATIVE_WORKSPACE_TOKEN T3_NATIVE_TEST_KEYBINDINGS     T3_NATIVE_TEST_ACP_CHAT T3_NATIVE_TEST_PROVIDER_CATALOG
server_target="${CARGO_TARGET_DIR:-"$root/target"}"
desktop_target="${T3_DESKTOP_TARGET_DIR:-"$root/desktop/target"}"
if [[ "$server_target" != /* || "$desktop_target" != /* ]]; then
    echo 'Build-cache overrides must be absolute paths.' >&2
    exit 2
fi
if ((build)); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server ${cargo_extra[@]+"${cargo_extra[@]}"}
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml ${cargo_extra[@]+"${cargo_extra[@]}"}
fi
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x "$server" || ! -x "$desktop" ]]; then
    echo 'Preview binaries were not found. Try starting without --no-build.' >&2
    exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/t3-native-projects.XXXXXXXX")"
server_pid=
desktop_pid=
cleanup() {
    local status=$? pid i
    trap - EXIT
    trap '' INT TERM HUP
    for pid in "$desktop_pid" "$server_pid"; do
        [[ -n "$pid" ]] || continue
        kill -TERM "$pid" 2>/dev/null || true
        for ((i=0; i<30; i++)); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 0.1
        done
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    rm -rf -- "$scratch"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

if [[ -z "$state" ]]; then
    state="$scratch/state"
    mkdir -- "$state"
    if [[ $mode == --check-native-projects ]] && ((synthetic_chat)); then
        mode=--check-native-project-run
    fi
fi
mkdir -- "$scratch/server-tmp" "$scratch/desktop-tmp"
nonce="$(openssl rand -hex 32)"
[[ "$nonce" =~ ^[0-9a-f]{64}$ ]]
TMPDIR="$scratch/server-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    "$server" --listen 127.0.0.1:0 --native-project-metadata --state-dir "$state" \
    ${server_args[@]+"${server_args[@]}"} >"$scratch/server.log" 2>&1 &
server_pid=$!

addr=
for ((i=0; i<100; i++)); do
    addr="$(sed -nE 's/^Listening on http:\/\/(127\.0\.0\.1:[1-9][0-9]{0,4}) \(Rust preview, loopback only\)$/\1/p' "$scratch/server.log")"
    [[ -z "$addr" ]] || break
    kill -0 "$server_pid" 2>/dev/null || break
    sleep 0.1
done
if [[ ! "$addr" =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]]; then
    echo 'The Rust project preview did not start. Use a dedicated private existing state directory.' >&2
    exit 1
fi
TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    "$desktop" --server "$addr" "$mode" ${appearance_args[@]+"${appearance_args[@]}"} &
desktop_pid=$!
status=0
wait "$desktop_pid" || status=$?
desktop_pid=
exit "$status"
