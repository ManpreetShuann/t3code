"""Exercise the native client's gated read-only ACP registry searches."""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile


def search(server, desktop, enabled, query):
    with tempfile.TemporaryDirectory() as state:
        env = os.environ.copy()
        env.pop("T3_NATIVE_TEST_PROVIDER_CATALOG", None)
        token = secrets.token_hex(32)
        env["T3_NATIVE_DESKTOP_BOOTSTRAP"] = token
        if enabled:
            env["T3_NATIVE_TEST_PROVIDER_CATALOG"] = "1"
        with subprocess.Popen(
            [server.resolve(), "--state-dir", state, "--listen", "127.0.0.1:0", "--test-thread-fixture"],
            env=env, stderr=subprocess.PIPE, text=True,
        ) as child:
            try:
                line = child.stderr.readline()
                assert line.startswith("Listening on http://"), line
                address = line.split()[2].removeprefix("http://")
                result = subprocess.run(
                    [desktop.resolve(), "--server", address, f"--search-test-registry={query}"],
                    env=env, capture_output=True, text=True, timeout=12,
                )
                assert token not in result.stdout + result.stderr
                assert "t3_native_" not in result.stdout + result.stderr
                assert result.returncode == 0, result.stderr
                return json.loads(result.stdout)
            finally:
                child.terminate()
                child.wait(timeout=5)


def check(server, desktop):
    assert search(server, desktop, False, "") == {"available": False}
    all_rows = search(server, desktop, True, "")
    assert all_rows["available"] is True
    assert {row["id"] for row in all_rows["agents"]} == {"rust-fixture-atlas", "rust-fixture-beacon"}
    atlas = search(server, desktop, True, "  ATLAS ")
    assert atlas["available"] is True and [row["id"] for row in atlas["agents"]] == ["rust-fixture-atlas"]
    assert search(server, desktop, True, "this-does-not-match") == {"available": True, "agents": []}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native registry transport verified disabled, browse, filtered and empty states.")
