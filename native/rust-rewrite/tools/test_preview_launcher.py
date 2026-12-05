"""Launcher contract tests, without Cargo, a display, or a network listener.

Run from native/rust-rewrite: python3 -m unittest discover -s tools -p test_preview_launcher.py
"""

import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import unittest


LAUNCHER = Path(__file__).resolve().with_name("run_preview.sh")
NONCE = "ab" * 32
SERVER = r'''#!/usr/bin/env python3
import os
from pathlib import Path
import sys
import time

root = Path(os.environ["HARNESS_ROOT"])
assert len(sys.argv) == 8, sys.argv
assert sys.argv[1:4] == ["--listen", "127.0.0.1:0", "--state-dir"]
assert Path(sys.argv[4]).parent.parent == root / "scratch"
assert sys.argv[5:] == ["--test-thread-fixture", "--test-turn-submit", "--test-acp-drafts"]
assert os.environ["T3_NATIVE_TEST_ACP_CHAT"] == "1"
assert os.environ["T3_NATIVE_TEST_PROVIDER_CATALOG"] == "1"
assert os.environ["T3_NATIVE_DESKTOP_BOOTSTRAP"] == "ab" * 32
assert "T3_NATIVE_DESKTOP_READINESS_SECRET" not in os.environ
if os.environ.get("HARNESS_BAD_START"):
    print("controlled startup failure", file=sys.stderr)
    sys.exit(3)
(root / "server.pid").write_text(str(os.getpid()))
print("Listening on http://127.0.0.1:32329 (Rust preview, loopback only)", file=sys.stderr, flush=True)
while True:
    time.sleep(1)
'''
DESKTOP = r'''#!/usr/bin/env python3
import os
from pathlib import Path
import sys
import time

assert sys.argv[1:] == ["--server", "127.0.0.1:32329", "--check-test-acp-chat"]
assert os.environ["T3_NATIVE_DESKTOP_BOOTSTRAP"] == "ab" * 32
root = Path(os.environ["HARNESS_ROOT"])
pid = root / "desktop.pid"
pending = pid.with_suffix(".tmp")
pending.write_text(str(os.getpid()))
pending.replace(pid)
if os.environ.get("HARNESS_HOLD"):
    while True:
        time.sleep(1)
sys.exit(int(os.environ.get("HARNESS_DESKTOP_EXIT", "0")))
'''


@unittest.skipUnless(os.name == "posix", "the preview launcher requires POSIX tools")
class PreviewLauncherTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="test-t3-launcher-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        for name in ("server/debug", "desktop/debug", "scratch", "bin"):
            (self.root / name).mkdir(parents=True)
        self.env = {
            **os.environ,
            "PATH": f"{self.root / 'bin'}:{os.environ['PATH']}",
            "CARGO_TARGET_DIR": str(self.root / "server"),
            "T3_DESKTOP_TARGET_DIR": str(self.root / "desktop"),
            "TMPDIR": str(self.root / "scratch"),
            "HARNESS_ROOT": str(self.root),
            "T3_NATIVE_DESKTOP_READINESS_SECRET": "ignored-inherited-test-value",
            "T3_NATIVE_DESKTOP_BOOTSTRAP": "not-the-test-nonce",
        }
        self.stub("server/debug/t3-native-server", SERVER)
        self.stub("desktop/debug/t3-native-desktop", DESKTOP)
        self.stub("bin/openssl", f"#!/bin/sh\nprintf '%s\\n' '{NONCE}'\n")
        self.stub("bin/uname", "#!/bin/sh\necho Linux\n")
        self.command = ["bash", str(LAUNCHER), "--headless", "--no-build"]

    def stub(self, name, text):
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        path.chmod(0o700)

    def spawn(self, **extra_env):
        return subprocess.Popen(
            self.command,
            env={**self.env, **extra_env},
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    def assert_clean(self, *pid_files):
        self.assertEqual(list((self.root / "scratch").iterdir()), [])
        for name in pid_files:
            pid = int((self.root / name).read_text())
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def run_launcher(self, **extra_env):
        with self.spawn(**extra_env) as launcher:
            try:
                out, err = launcher.communicate(timeout=12)
            finally:
                if launcher.poll() is None:
                    launcher.terminate()
                    launcher.communicate(timeout=10)
            return launcher.returncode, out, err

    def test_headless_ready_and_cleanup(self):
        status, out, err = self.run_launcher()
        self.assertEqual((status, err), (0, ""))
        self.assertIn("synthetic ACP only", out)
        self.assertNotIn(NONCE, out + err)
        self.assert_clean("server.pid", "desktop.pid")

    def test_desktop_failure_retains_exit_status(self):
        status, _, err = self.run_launcher(HARNESS_DESKTOP_EXIT="11")
        self.assertEqual((status, err), (11, ""))
        self.assert_clean("server.pid", "desktop.pid")

    def test_server_failure_never_launches_desktop(self):
        status, _, err = self.run_launcher(HARNESS_BAD_START="1")
        self.assertEqual(status, 1)
        self.assertIn("did not start", err)
        self.assertIn("controlled startup failure", err)
        self.assertFalse((self.root / "desktop.pid").exists())
        self.assert_clean()

    def test_termination_stops_both_children(self):
        with self.spawn(HARNESS_HOLD="1") as launcher:
            try:
                deadline = time.monotonic() + 10
                while not (self.root / "desktop.pid").exists():
                    if launcher.poll() is not None or time.monotonic() >= deadline:
                        self.fail("desktop did not start")
                    time.sleep(0.02)
                launcher.send_signal(signal.SIGTERM)
                _, err = launcher.communicate(timeout=5)
                self.assertEqual((launcher.returncode, err), (143, ""))
            finally:
                if launcher.poll() is None:
                    launcher.terminate()
                    launcher.communicate(timeout=10)
        self.assert_clean("server.pid", "desktop.pid")


if __name__ == "__main__":
    unittest.main()
