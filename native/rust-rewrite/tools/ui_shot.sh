#!/usr/bin/env bash
# Screenshot one screen of the `--app` port against a disposable server.
# Use live-home to exercise the desktop-managed server and real empty workspace.
# Usage: bash tools/ui_shot.sh SCREEN_ID OUT.png [--theme dark|light] [--size WxH]
#
# Starts t3-native-server on a temporary state directory and a generated
# workspace, with a synthetic bootstrap credential and --workspace-services,
# runs the desktop on that screen under tools/ui_capture.sh, then stops the
# server and removes everything it wrote. It never reads real T3 data.
#
# Override T3_NATIVE_SERVER_BIN or T3_NATIVE_DESKTOP_BIN to shoot other builds.
set -euo pipefail
[[ $# -ge 2 ]] || { echo 'usage: ui_shot.sh SCREEN_ID OUT.png [--theme dark|light] [--size WxH]' >&2; exit 2; }
screen=$1; out=$2; shift 2
theme=dark; size=1280x800
while [[ $# -gt 0 ]]; do
    case $1 in
        --theme) theme=$2; shift 2 ;;
        --size) size=$2; shift 2 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
done
[[ $theme == dark || $theme == light ]] || { echo "--theme takes dark or light" >&2; exit 2; }

here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
server_bin=${T3_NATIVE_SERVER_BIN:-$here/target/debug/t3-native-server}
desktop_bin=${T3_NATIVE_DESKTOP_BIN:-$here/desktop/target/debug/t3-native-desktop}
[[ -x $server_bin ]] || {
    echo "building t3-native-server" >&2
    (cd "$here" && CARGO_TARGET_DIR= CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
        cargo build --locked -p t3-native-server --target-dir target >&2)
}
[[ -x $desktop_bin ]] || {
    echo "building t3-native-desktop" >&2
    (cd "$here" && CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
        CARGO_TARGET_DIR="$here/desktop/target" \
        cargo build --locked --manifest-path desktop/Cargo.toml >&2)
}

work=$(mktemp -d -t t3-ui-shot-XXXXXX)
mkdir -p "$work/state" "$work/workspace"
printf 'generated\n' > "$work/workspace/README.md"
credential=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
server=
cleanup() {
    [[ -n $server ]] && kill "$server" 2>/dev/null
    [[ -n $server ]] && wait "$server" 2>/dev/null
    rm -rf "$work"
    true
}
trap cleanup EXIT
export T3_NATIVE_DESKTOP_CONFIG_DIR="$work/config"
if [[ $screen == live-home ]]; then
    # Let the desktop launch and authenticate its own disposable server.
    port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    env -u T3_NATIVE_DESKTOP_BOOTSTRAP bash "$here/tools/ui_capture.sh" "$out" --wait 25 --size "$size" -- \
        "$desktop_bin" --server "127.0.0.1:$port" --appearance "$theme" --app \
        --spawn-server "$server_bin" --workspace-dir "$work/workspace" --state-dir "$work/state"
    exit
fi

T3_NATIVE_DESKTOP_BOOTSTRAP=$credential SHELL=/bin/sh \
    GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
    "$server_bin" --listen 127.0.0.1:0 --state-dir "$work/state" \
    --workspace-services "$work/workspace" > "$work/server.out" 2> "$work/server.err" &
server=$!
address=
for _ in $(seq 1 100); do
    address=$(sed -n 's#^Listening on http://\([^ ]*\).*#\1#p' "$work/server.err" | head -1)
    [[ -n $address ]] && break
    kill -0 "$server" 2>/dev/null || { echo "the server exited:" >&2; cat "$work/server.err" >&2; exit 1; }
    sleep 0.1
done
[[ -n $address ]] || { echo "the server never announced its address" >&2; cat "$work/server.err" >&2; exit 1; }

T3_NATIVE_DESKTOP_BOOTSTRAP=$credential \
    bash "$here/tools/ui_capture.sh" "$out" --wait 25 --size "$size" -- \
    "$desktop_bin" --server "$address" --appearance "$theme" --app --app-screen "$screen"
