#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'HELP'
Usage: bash tools/run_scripted_engine.sh [--offline | --help]

Run the generated Rust chat-engine completion and Stop examples against
disposable SQLite state. The example does not start the desktop or a server,
read existing app state, or contact a live provider.

Cargo may fetch locked build dependencies unless --offline is supplied.
HELP
}

cargo_extra=()
case "$#:${1-}" in
    0:) ;;
    1:--offline) cargo_extra+=(--offline) ;;
    1:--help) usage; exit 0 ;;
    *)
        printf '%s\n' 'Expected no arguments, --offline, or --help.' >&2
        usage >&2
        exit 2
        ;;
esac

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$root"
exec cargo run --locked -p t3-native-server --example scripted_engine "${cargo_extra[@]}"
