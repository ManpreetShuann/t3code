#!/usr/bin/env bash
# Start the separate GPUI viewer for an explicit manifest of local source files.
set -euo pipefail
umask 077
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

usage() {
    printf '%s\n' 'Usage: bash tools/run_local_workspace.sh [--headless] [--appearance=dark|light|system] [--no-build] /absolute/project relative/source [relative/source ...]'
}
headless=0
build=1
appearance_args=()
while (($#)); do
    case "$1" in
        --headless) headless=1; shift ;;
        --appearance=dark|--appearance=light|--appearance=system)
            appearance_args=(--appearance "${1#*=}"); shift ;;
        --appearance=*)
            echo 'Appearance must be dark, light, or system.' >&2
            exit 2 ;;
        --no-build) build=0; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        -*) usage >&2; exit 2 ;;
        *) break ;;
    esac
done

if [[ $(uname -s) != Linux ]]; then
    echo 'Approved local workspace preview currently requires Linux.' >&2
    exit 1
fi
if (($# < 2 || $# > 33)) || [[ $1 != /* || $1 == / ]]; then
    usage >&2
    exit 2
fi
project=$1
shift
manifest=()
for file in "$@"; do
    manifest+=("--workspace-file=$file")
done

server_target=${CARGO_TARGET_DIR:-"$ROOT/target"}
desktop_target=${T3_DESKTOP_TARGET_DIR:-"$ROOT/desktop/target"}
if [[ $server_target != /* || $desktop_target != /* ]]; then
    echo 'Build-cache overrides must be absolute paths.' >&2
    exit 2
fi
if ((build)); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml
fi
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x $server || ! -x $desktop ]]; then
    echo 'Build the native server and desktop first.' >&2
    exit 1
fi

# Keep the workspace token distinct from all fixture credentials and only in
# the environment of this launch. Never print the token or use it in a URL.
unset T3_NATIVE_DESKTOP_BOOTSTRAP T3_NATIVE_DESKTOP_READINESS_SECRET T3_NATIVE_TEST_ACP_CHAT
export T3_NATIVE_WORKSPACE_TOKEN
T3_NATIVE_WORKSPACE_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
scratch="$(mktemp -d)"
pid=
cleanup() {
    if [[ -n $pid ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

"$server" --listen 127.0.0.1:0 "--workspace-root=$project" "${manifest[@]}" >"$scratch/server.log" 2>&1 &
pid=$!
address=
for ((i=0; i<100; i++)); do
    if ! kill -0 "$pid" 2>/dev/null; then
        break
    fi
    line="$(head -n 1 "$scratch/server.log")"
    if [[ $line =~ ^Workspace\ listening\ on\ (127\.0\.0\.1:[0-9]+)$ ]]; then
        address=${BASH_REMATCH[1]}
        break
    fi
    sleep 0.1
done
if [[ -z $address ]]; then
    # Do not echo server logs: startup errors may contain local details.
    echo 'Could not start approved local workspace mode. Check the Linux version and approved file list.' >&2
    exit 1
fi
if ((headless)); then
    mode=--check-local-workspace
else
    mode=--local-workspace
fi
"$desktop" --server "$address" "$mode" ${appearance_args[@]+"${appearance_args[@]}"}
