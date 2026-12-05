"""Use the GPUI binary's transcript client against a disposable Rust server."""
import argparse
import os
from pathlib import Path
import secrets
import subprocess
import tempfile


def check(server, desktop, fixture):
    with tempfile.TemporaryDirectory() as state:
        nonce = secrets.token_hex(32)
        env = {**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
        args = [server.resolve(), "--listen", "127.0.0.1:0", "--state-dir", state]
        if fixture:
            args.append("--test-thread-fixture")
        with subprocess.Popen(args, env=env, stderr=subprocess.PIPE, text=True) as proc:
            try:
                address = proc.stderr.readline().split()[2].removeprefix("http://")
                def read():
                    result = subprocess.run(
                        [desktop.resolve(), "--server", address, "--print-test-thread"],
                        env=env, text=True, capture_output=True, timeout=15,
                    )
                    assert nonce not in result.stdout + result.stderr
                    return result

                result = read()
                if fixture:
                    assert result.returncode == 0, result.stderr
                    assert result.stdout.splitlines() == [
                        "Release launch check",
                        "Does the release open?",
                        "The release opens and shows this thread.",
                    ]
                else:
                    assert result.returncode != 0 and not result.stdout
                reused = read()
                assert reused.returncode != 0 and not reused.stdout
                assert "Test sign-in failed" in reused.stderr
            finally:
                proc.terminate()
                proc.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    options = parser.parse_args()
    for fixture in [False, True]:
        check(options.server, options.desktop, fixture)
    print("Native transcript client passed opt-in, one-time login, and synthetic transcript checks.")
