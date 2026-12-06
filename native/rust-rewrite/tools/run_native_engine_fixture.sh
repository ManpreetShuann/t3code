#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'HELP'
Usage: bash tools/run_native_engine_fixture.sh [--headless] [--offline] [--no-build]
       bash tools/run_native_engine_fixture.sh --help

Open a read-only native desktop view of the generated Rust engine report,
or verify the report without opening a window with --headless. The runner
passes the report on stdin; it does not start a service, contact an actual
provider, or open existing app data.

Cargo may fetch locked build dependencies unless --offline is supplied.
Use --no-build to run the already built example and desktop binaries.
HELP
}

if [[ $# -eq 1 && $1 == --help ]]; then
    usage
    exit 0
fi

headless=0
offline=0
no_build=0
for flag in "$@"; do
    case "$flag" in
        --headless) if ((headless)); then break; fi; headless=1 ;;
        --offline) if ((offline)); then break; fi; offline=1 ;;
        --no-build) if ((no_build)); then break; fi; no_build=1 ;;
        *) break ;;
    esac
    shift
done
if (($#)); then
    usage >&2
    exit 2
fi

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$root"
server_target="${CARGO_TARGET_DIR:-$root/target}"
desktop_target="${T3_DESKTOP_TARGET_DIR:-$root/desktop/target}"
if [[ $server_target != /* || $desktop_target != /* ]]; then
    printf '%s\n' 'CARGO_TARGET_DIR and T3_DESKTOP_TARGET_DIR must be absolute paths.' >&2
    exit 2
fi

if ((!no_build)); then
    cargo_extra=()
    if ((offline)); then cargo_extra+=(--offline); fi
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server --example scripted_engine "${cargo_extra[@]}"
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml "${cargo_extra[@]}"
fi

reporter="$server_target/debug/examples/scripted_engine"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x $reporter || ! -x $desktop ]]; then
    printf '%s\n' 'Fixture binaries were not found. Try starting without --no-build.' >&2
    exit 1
fi

report="$(mktemp "${TMPDIR:-/tmp}/t3-engine-report.XXXXXXXXXX")"
trap 'rm -f -- "$report"' EXIT
# Read one byte past the protocol cap. Never start the desktop if the
# producer failed or if the report would be truncated.
"$reporter" --wire-report | head -c 1025 > "$report"
count="$(wc -c < "$report")"
if ((count == 0 || count > 1024)); then
    printf '%s\n' 'Generated engine report has an invalid size.' >&2
    exit 1
fi

desktop_args=(--scripted-engine-fixture)
if ((headless)); then desktop_args+=(--headless); fi
"$desktop" "${desktop_args[@]}" < "$report"
