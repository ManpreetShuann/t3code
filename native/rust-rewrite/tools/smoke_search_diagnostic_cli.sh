#!/usr/bin/env bash
# Guard the standalone desktop mode without launching a server or a GUI.
set +x
set -euo pipefail
if (($# != 1)) || [[ ! -x "${1:-}" ]]; then
    echo 'Usage: bash tools/smoke_search_diagnostic_cli.sh /path/to/t3-native-desktop' >&2
    exit 2
fi

python3 - "$1" <<'PY'
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile

desktop = str(Path(sys.argv[1]).resolve())
key = "T3_NATIVE_DESKTOP_BOOTSTRAP"

with tempfile.TemporaryDirectory(prefix="t3-search-cli-") as scratch:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        host, port = listener.getsockname()
        base = [desktop, "--server", f"{host}:{port}"]

        def check(extra, credential, status, marker, mode="--check-search-stream-fixture"):
            # A disposable home and environment even if a bad CLI invokes an
            # ordinary mode. The listener must never receive a TCP connect.
            env = {"HOME": scratch, "TMPDIR": scratch}
            if credential is not None:
                env[key] = credential
            run = subprocess.run(
                [*base, mode, *extra], env=env, cwd=scratch, timeout=6, capture_output=True,
            )
            if select.select([listener], [], [], 0)[0]:
                raise SystemExit(f"Unexpected network connection for {extra or 'invalid bootstrap'}.")
            if run.returncode != status or marker not in run.stderr or run.stdout:
                raise SystemExit(f"Unexpected CLI result for {extra or 'invalid bootstrap'}.")

        incompatible = b"Use --check-search-stream-fixture with --server only."
        for extra in [
            ["--app"],
            ["--appearance", "dark"],
            ["--native-projects"],
            ["--local-workspace"],
            ["--test-thread"],
        ]:
            check(extra, "a" * 64, 2, incompatible)

        invalid = b"Use a fresh disposable loopback search fixture and bootstrap credential."
        for credential in [None, "", "short", "A" * 64, "0" * 64]:
            check([], credential, 1, invalid)
        new_incompatible = b"Use the selected Find fixture mode with --server only"
        for mode in ["--run-search-stream-fixture", "--check-search-stream-display"]:
            for extra in [["--app"], ["--native-projects"], ["--local-workspace"]]:
                check(extra, "a" * 64, 2, new_incompatible, mode)
            for credential in [None, "0" * 64]:
                check([], credential, 1, invalid, mode)
        check(["--appearance", "dark"], "a" * 64, 2, new_incompatible, "--check-search-stream-display")
        check(["--appearance", "dark"], None, 1, invalid, "--run-search-stream-fixture")

print("Native streaming Find CLI isolation passed without a connection.")
PY
