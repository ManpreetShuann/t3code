"""Exercise the native draft save/list gate without opening the GPUI window."""
import argparse
from pathlib import Path
import os
import secrets
import subprocess
import tempfile


def run(server, desktop, enabled):
    with tempfile.TemporaryDirectory() as scratch:
        token = secrets.token_hex(32)
        env = {**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": token, "TMPDIR": scratch}
        argv = [server.resolve(), "--listen", "127.0.0.1:0", "--test-thread-fixture",
                "--state-dir", str(Path(scratch) / "fixture")]
        if enabled:
            argv.append("--test-acp-drafts")
        with subprocess.Popen(argv, env=env, stderr=subprocess.PIPE, text=True) as child:
            try:
                line = child.stderr.readline()
                assert line.startswith("Listening on http://"), line
                address = line.split()[2].removeprefix("http://")
                result = subprocess.run(
                    [desktop.resolve(), "--server", address, "--check-test-acp-drafts"],
                    env=env, capture_output=True, text=True, timeout=15,
                )
                assert token not in result.stdout + result.stderr
                assert "t3_native_" not in result.stdout + result.stderr
                assert "fixture executable" not in result.stdout + result.stderr
                if enabled:
                    assert result.returncode == 0, result.stderr
                    assert result.stdout.strip() == "Created two disabled test ACP drafts, removed one, and verified the other remains."
                else:
                    assert result.returncode == 1 and not result.stdout
                    assert "did not enable temporary ACP draft saving" in result.stderr
            finally:
                child.terminate()
                child.wait(timeout=5)
        assert not list(Path(scratch).glob("t3-acp-drafts-*"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    run(args.server, args.desktop, False)
    run(args.server, args.desktop, True)
    print("Native ACP drafts verified disabled by default, opt-in save/list/remove and cleanup.")
