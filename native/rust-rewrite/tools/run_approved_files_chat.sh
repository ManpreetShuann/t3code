#!/usr/bin/env bash
# Run the disposable native chat with a separate, explicitly approved file view.
set +x
set -euo pipefail
umask 077

usage() {
    cat <<'HELP'
Usage: bash tools/run_approved_files_chat.sh [--headless] [--read-only] [--appearance=dark|light|system] [--offline] [--no-build] /absolute/project relative/source [relative/source ...]
  Linux only. Files are individually approved for read-only preview, not
  attached to messages or sent to providers. Do not pass sensitive files.
  Chat uses disposable sample data; no accounts or real T3 database.
HELP
}

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
headless=0
read_only=0
build=1
appearance_args=()
cargo_extra=()
while (($#)); do
    case "$1" in
        --headless) headless=1; shift ;;
        --read-only) read_only=1; shift ;;
        --appearance=dark|--appearance=light|--appearance=system)
            appearance_args=(--appearance "${1#*=}"); shift ;;
        --appearance=*)
            echo 'Appearance must be dark, light, or system.' >&2
            exit 2 ;;
        --offline) cargo_extra=(--offline); shift ;;
        --no-build) build=0; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        -*) usage >&2; exit 2 ;;
        *) break ;;
    esac
done

if [[ $(uname -s) != Linux ]]; then
    echo 'Approved local files currently require Linux.' >&2
    exit 2
fi
if (($# < 2 || $# > 33)) || [[ $1 != /* || $1 == / ]]; then
    usage >&2
    exit 2
fi
if (( ! headless )) && [[ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    echo 'No Linux desktop session found. Open a desktop terminal or pass --headless.' >&2
    exit 2
fi
project=$1
shift
manifest=()
for file in "$@"; do
    manifest+=("--workspace-file=$file")
done

# Ignore caller-provided preview credentials and feature flags.
unset T3_NATIVE_DESKTOP_BOOTSTRAP T3_NATIVE_DESKTOP_READINESS_SECRET \
    T3_NATIVE_WORKSPACE_TOKEN T3_NATIVE_TEST_KEYBINDINGS \
    T3_NATIVE_TEST_ACP_CHAT T3_NATIVE_TEST_PROVIDER_CATALOG

server_target=${CARGO_TARGET_DIR:-"$root/target"}
desktop_target=${T3_DESKTOP_TARGET_DIR:-"$root/desktop/target"}
if [[ $server_target != /* || $desktop_target != /* ]]; then
    echo 'Build-cache overrides must be absolute paths.' >&2
    exit 2
fi
if ((build)); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server ${cargo_extra[@]+"${cargo_extra[@]}"}
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml ${cargo_extra[@]+"${cargo_extra[@]}"}
fi
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x $server || ! -x $desktop ]]; then
    echo 'Preview binaries were not found. Try starting without --no-build.' >&2
    exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/t3-native-approved-files-chat.XXXXXXXX")"
chat_pid=
workspace_pid=
desktop_pid=
cleanup() {
    local status=$? pid i running
    trap - EXIT
    trap '' INT TERM HUP
    for pid in "$desktop_pid" "$workspace_pid" "$chat_pid"; do
        [[ -z $pid ]] || kill -TERM "$pid" 2>/dev/null || true
    done
    for (( i=0; i<30; i++ )); do
        running=0
        for pid in "$desktop_pid" "$workspace_pid" "$chat_pid"; do
            if [[ -n $pid ]] && kill -0 "$pid" 2>/dev/null; then running=1; fi
        done
        ((running)) || break
        sleep 0.1
    done
    for pid in "$desktop_pid" "$workspace_pid" "$chat_pid"; do
        [[ -n $pid ]] || continue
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

# Fixture libraries may create temporary stores during startup. Keep those
# beneath the owned directory, even if a rejected manifest kills chat before
# Rust destructors can run. Precreate private logs before polling either child.
mkdir -- "$scratch/chat-tmp" "$scratch/workspace-tmp" "$scratch/desktop-tmp"
: >"$scratch/chat.log"
: >"$scratch/workspace.log"

# Never export these as shared launcher state. The workspace bearer and chat
# bootstrap nonce are passed directly to the processes that need them, never
# on a command line, in a URL, or back through launcher output.
chat_nonce="$(openssl rand -hex 32)"
workspace_bearer="$(openssl rand -hex 32)"
[[ $chat_nonce =~ ^[0-9a-f]{64}$ && $workspace_bearer =~ ^[0-9a-f]{64}$ && $chat_nonce != "$workspace_bearer" ]]

chat_args=(--test-thread-fixture)
desktop_args=(--test-thread)
if ((!read_only)); then
    chat_args+=(--test-turn-submit --test-acp-drafts)
    desktop_args+=(--test-acp-chat)
fi
if ((headless)); then
    desktop_args=(--check-approved-files-chat)
fi

# Both independent processes bind port zero. Match only their own log
# lines, using private files and never echoing raw startup errors.
TMPDIR="$scratch/chat-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$chat_nonce" \
T3_NATIVE_TEST_PROVIDER_CATALOG=1 \
T3_NATIVE_TEST_ACP_CHAT="$((!read_only))" \
    "$server" --listen 127.0.0.1:0 --state-dir "$scratch/chat-state" "${chat_args[@]}" \
    >"$scratch/chat.log" 2>&1 &
chat_pid=$!
TMPDIR="$scratch/workspace-tmp" T3_NATIVE_WORKSPACE_TOKEN="$workspace_bearer" \
    "$server" --listen 127.0.0.1:0 "--workspace-root=$project" "${manifest[@]}" \
    >"$scratch/workspace.log" 2>&1 &
workspace_pid=$!

chat_addr=
workspace_addr=
for ((i=0; i<100; i++)); do
    chat_addr="$(sed -nE 's/^Listening on http:\/\/(127\.0\.0\.1:[1-9][0-9]{0,4}) \(Rust preview, loopback only\)$/\1/p' "$scratch/chat.log")"
    workspace_addr="$(sed -nE 's/^Workspace listening on (127\.0\.0\.1:[1-9][0-9]{0,4})$/\1/p' "$scratch/workspace.log")"
    if [[ -n $chat_addr && -n $workspace_addr ]]; then break; fi
    kill -0 "$chat_pid" 2>/dev/null && kill -0 "$workspace_pid" 2>/dev/null || break
    sleep 0.1
done
if [[ ! $chat_addr =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]]; then
    echo 'The disposable Rust chat server did not start.' >&2
    exit 1
fi
if [[ ! $workspace_addr =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ || $workspace_addr == "$chat_addr" ]]; then
    echo 'The approved local file server did not start. Check your Linux version and approved file list.' >&2
    exit 1
fi

printf '%s\n' 'T3 native preview: disposable chat and a separate read-only approved file view.'
TMPDIR="$scratch/desktop-tmp" \
T3_NATIVE_DESKTOP_BOOTSTRAP="$chat_nonce" T3_NATIVE_WORKSPACE_TOKEN="$workspace_bearer" \
    "$desktop" --server "$chat_addr" --approved-files-server "http://$workspace_addr" \
    "${desktop_args[@]}" ${appearance_args[@]+"${appearance_args[@]}"} &
desktop_pid=$!
status=0
wait "$desktop_pid" || status=$?
desktop_pid=
exit "$status"
