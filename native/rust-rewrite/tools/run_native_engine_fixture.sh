#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'HELP'
Usage: bash tools/run_native_engine_fixture.sh [--interactive | --interactive-stop] [--headless] [--offline] [--no-build]
       bash tools/run_native_engine_fixture.sh --help

Open a read-only native desktop view of the generated Rust engine report,
or verify the report without opening a window with --headless. The runner
passes the report on stdin; it does not start a service, contact an actual
provider, or open existing app data.

With --interactive, Send sample triggers one generated prompt. The two
processes communicate over private local pipes, without a server listener.
This does not enable live providers or interactive Stop. With --headless,
the fixture sends the same sample automatically and prints the result on
stderr (stdout is reserved for the request in interactive mode).

With --interactive-stop, Send sample and Stop sample exercise a separate
generated Stop session over the same private pipes. With --headless, the
fixture exercises Stop automatically. This does not enable live providers
or the normal composer.

Cargo may fetch locked build dependencies unless --offline is supplied.
Use --no-build to run the already built example and desktop binaries.
HELP
}

if [[ $# -eq 1 && $1 == --help ]]; then
    usage
    exit 0
fi

interactive=0
headless=0
offline=0
no_build=0
for flag in "$@"; do
    case "$flag" in
        --interactive) if ((interactive)); then break; fi; interactive=1 ;;
        --interactive-stop) if ((interactive)); then break; fi; interactive=2 ;;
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

if ((interactive)); then
    exchange="$(mktemp -d "${TMPDIR:-/tmp}/t3-engine-pipes.XXXXXXXXXX")"
    # Absolute paths also keep the FIFO names from being interpreted as flags.
    [[ $exchange == /* ]] || exchange="$PWD/$exchange"
    reporter_pid=
    desktop_pid=
    cleanup_exchange() {
        # These are only the two children launched below. Reap both on error
        # or interruption, including a child blocked opening a FIFO.
        local pid
        for pid in "$desktop_pid" "$reporter_pid"; do
            if [[ -n $pid ]]; then
                kill -TERM "$pid" 2>/dev/null || :
            fi
        done
        for pid in "$desktop_pid" "$reporter_pid"; do
            if [[ -n $pid ]]; then
                wait "$pid" 2>/dev/null || :
            fi
        done
        rm -f -- "$exchange/request" "$exchange/response"
        rmdir -- "$exchange"
    }
    trap cleanup_exchange EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkfifo -m 600 "$exchange/request" "$exchange/response"

    desktop_args=(--interactive-scripted-engine-fixture)
    reporter_arg=--request-wire
    if ((interactive == 2)); then
        desktop_args=(--interactive-stop-scripted-engine-fixture)
        reporter_arg=--stop-session-wire
    fi
    if ((headless)); then desktop_args+=(--headless); fi
    # Open the request first on both sides, then the response. The shell
    # applies each process's redirections left-to-right, pairing FIFO opens.
    "$reporter" "$reporter_arg" < "$exchange/request" > "$exchange/response" &
    reporter_pid=$!
    "$desktop" "${desktop_args[@]}" > "$exchange/request" < "$exchange/response" &
    desktop_pid=$!

    if wait "$desktop_pid"; then
        desktop_pid=
    else
        status=$?
        desktop_pid=
        exit "$status"
    fi
    if wait "$reporter_pid"; then
        reporter_pid=
        exit 0
    else
        status=$?
        reporter_pid=
        exit "$status"
    fi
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
