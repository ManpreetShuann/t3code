#!/usr/bin/env bash
# Verify the native Find transport against an isolated in-memory fixture.
set +x
set -euo pipefail
umask 077

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
build=1
extra=()
mode=--check-search-stream-fixture
while (($#)); do
    case "$1" in
        --no-build) build=0 ;;
        --offline) extra=(--offline) ;;
        --display-check|--interactive)
            if [[ $mode != --check-search-stream-fixture ]]; then
                echo 'Choose either --display-check or --interactive.' >&2
                exit 2
            fi
            if [[ $1 == --interactive ]]; then
                mode=--run-search-stream-fixture
            else
                mode=--check-search-stream-display
            fi ;;
        -h|--help)
            echo 'Usage: bash tools/check_search_stream_fixture.sh [--display-check | --interactive] [--offline] [--no-build]'
            exit 0 ;;
        *) echo 'Usage: bash tools/check_search_stream_fixture.sh [--display-check | --interactive] [--offline] [--no-build]' >&2; exit 2 ;;
    esac
    shift
done

server_target="${CARGO_TARGET_DIR:-"$root/target"}"
desktop_target="${T3_DESKTOP_TARGET_DIR:-"$root/desktop/target"}"
# Resolve relative target directories the same way as these cargo invocations.
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if ((build)); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked "${extra[@]}" -p t3-native-server
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked "${extra[@]}" --manifest-path desktop/Cargo.toml
fi
if [[ ! -x "$server" || ! -x "$desktop" ]]; then
    echo 'Build the native server and desktop first.' >&2
    exit 2
fi

scratch="$(mktemp -d)"
pid=
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
nonce="$(openssl rand -hex 32)"
T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" "$server" --enable-search-stream-fixture --listen 127.0.0.1:0 >"$scratch/server.log" 2>&1 &
pid=$!
address=
for ((attempt=0; attempt<150; attempt++)); do
    address="$(sed -nE 's/^Listening on http:\/\/(127\.0\.0\.1:[1-9][0-9]{0,4}) \(search stream fixture, loopback only\)$/\1/p' "$scratch/server.log")"
    if [[ "$address" =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]]; then
        break
    fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.05
done
if [[ ! "$address" =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]]; then
    echo 'Disposable search fixture did not become ready.' >&2
    exit 1
fi

T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" "$desktop" --server "$address" "$mode"
