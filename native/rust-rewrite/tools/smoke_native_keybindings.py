"""Run the real native app keybindings check against disposable state."""
import argparse
from pathlib import Path
import os
import re
import secrets
import select
import subprocess
import tempfile


def check(server, desktop):
    for enabled in (False, True):
        with tempfile.TemporaryDirectory(prefix="t3-native-keybindings-") as state:
            sentinel = Path(state) / "keybindings.json"
            saved = '[{"key":"mod+q","command":"script.unused-sentinel.run"}]'
            sentinel.write_text(saved)
            nonce = secrets.token_hex(32)
            env = {
                "PATH": os.environ.get("PATH", ""),
                "HOME": state,
                "TMPDIR": state,
                "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
                "T3_NATIVE_TEST_KEYBINDINGS": "1" if enabled else "0",
            }
            with subprocess.Popen(
                [server.resolve(), "--listen", "127.0.0.1:0", "--test-thread-fixture", "--state-dir", state],
                env=env, stderr=subprocess.PIPE, text=True,
            ) as proc:
                try:
                    assert select.select([proc.stderr], [], [], 8)[0], "Disposable startup timed out."
                    ready = re.match(r"^Listening on http://(127\.0\.0\.1:[1-9][0-9]{0,4})\s", proc.stderr.readline())
                    assert ready is not None, "Disposable fixture did not start."
                    result = subprocess.run(
                        [desktop.resolve(), "--server", ready[1], "--app", "--app-fixture",
                         "--app-screen", "settings-keybindings", "--check-app"],
                        env=env, text=True, capture_output=True, timeout=15,
                    )
                    assert nonce not in result.stdout + result.stderr
                    if enabled:
                        assert result.returncode == 0, result.stderr
                        assert "verified all 93 pinned keybinding defaults" in result.stdout
                    else:
                        assert result.returncode != 0 and not result.stdout
                        assert "opt-in defaults fixture" in result.stderr
                finally:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=2)
            assert sentinel.read_text() == saved


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    options = parser.parse_args()
    check(options.server, options.desktop)
    print("Native keybindings verified 93 ordered fixture defaults and no file changes.")
