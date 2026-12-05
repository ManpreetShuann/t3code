"""Read sanitized provider settings metadata through the native authenticated client."""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile


def read(server, desktop, fixture, catalog):
    with tempfile.TemporaryDirectory() as state:
        env = os.environ.copy()
        env.pop("T3_NATIVE_TEST_PROVIDER_CATALOG", None)
        nonce = secrets.token_hex(32)
        env["T3_NATIVE_DESKTOP_BOOTSTRAP"] = nonce
        if catalog:
            env["T3_NATIVE_TEST_PROVIDER_CATALOG"] = "1"
        flags = ["--test-thread-fixture"] if fixture else []
        with subprocess.Popen(
            [server.resolve(), "--state-dir", state, "--listen", "127.0.0.1:0", *flags],
            env=env,
            stderr=subprocess.PIPE,
            text=True,
        ) as process:
            try:
                line = process.stderr.readline()
                assert line.startswith("Listening on http://"), line
                address = line.split()[2].removeprefix("http://")
                result = subprocess.run(
                    [desktop.resolve(), "--server", address, "--print-test-providers"],
                    text=True, capture_output=True, env=env, timeout=12,
                )
                assert nonce not in result.stdout + result.stderr
                assert "t3_native_" not in result.stdout + result.stderr
                assert result.returncode == 0, result.stderr
                return json.loads(result.stdout)
            finally:
                process.terminate()
                process.wait(timeout=5)


def check(server, desktop):
    assert read(server, desktop, True, False) == []
    rows = read(server, desktop, True, True)
    assert {row["driver"]: row["name"] for row in rows} == {
        "codex": "Codex (test fixture)", "acpRegistry": "ACP Registry (test fixture)",
    }
    assert all(not row["installed"] and not row["enabled"] and row["state"] == "Unsupported runtime" for row in rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native Providers metadata verified: empty by default and unsupported in opt-in fixture.")
