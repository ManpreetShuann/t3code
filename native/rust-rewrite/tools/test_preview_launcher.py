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
assert sys.argv[1:4] == ["--listen", "127.0.0.1:0", "--state-dir"]
assert Path(sys.argv[4]).parent.parent == root / "scratch"
writable_flags = ["--test-turn-submit", "--test-acp-drafts"]
read_only = bool(os.environ.get("HARNESS_READ_ONLY") or os.environ.get("HARNESS_APP"))
assert sys.argv[5:] == ["--test-thread-fixture"] + ([] if read_only else writable_flags)
assert os.environ.get("T3_NATIVE_TEST_ACP_CHAT") == (None if read_only else "1")
assert "T3_NATIVE_TEST_KEYBINDINGS" not in os.environ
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

flag = "--print-test-thread" if os.environ.get("HARNESS_READ_ONLY") else "--check-test-acp-chat"
expected = ["--server", "127.0.0.1:32329"]
if os.environ.get("HARNESS_APP"):
    expected += ["--app", "--app-fixture"]
    if os.environ.get("HARNESS_CHECK_APP"):
        expected += ["--check-app"]
    if screen := os.environ.get("HARNESS_APP_SCREEN"):
        expected += ["--app-screen", screen]
    if appearance := os.environ.get("HARNESS_APPEARANCE"):
        expected += ["--appearance", appearance]
else:
    expected += [flag]
assert sys.argv[1:] == expected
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
            "T3_NATIVE_TEST_ACP_CHAT": "should-never-inherit",
            "T3_NATIVE_TEST_KEYBINDINGS": "should-never-inherit",
        }
        self.stub("server/debug/t3-native-server", SERVER)
        self.stub("desktop/debug/t3-native-desktop", DESKTOP)
        self.stub("bin/openssl", f"#!/bin/sh\nprintf '%s\\n' '{NONCE}'\n")
        self.stub("bin/uname", '#!/bin/sh\ncase "$1" in -m) echo x86_64;; *) echo Linux;; esac\n')
        (self.root / "server/debug/examples").mkdir()
        self.stub("server/debug/examples/two_slot_stoppable_bound_acp_desktop",
                  '#!/bin/sh\nprintf "%s\\n" "$@"\n')
        self.stub("server/debug/examples/selected_bound_acp_desktop",
                  '#!/bin/sh\nprintf "%s\\n" "$@"\n')
        self.command = ["bash", str(LAUNCHER), "--headless", "--no-build"]

    def test_original_modes_use_supervisor_directly(self):
        expected_desktop = self.root / "desktop/debug/t3-native-desktop"
        for options, expected in (
            (["--original-chat"], "--headless-original-thread-two"),
            (["--original-reopen"], "--headless-original-thread-history"),
        ):
            result = subprocess.run(
                self.command + options, env=self.env, capture_output=True, text=True,
                check=True, timeout=3,
            )
            self.assertEqual(result.stdout.splitlines()[1:], [expected, str(expected_desktop)])
            self.assertFalse((self.root / "server.pid").exists())

    def test_selected_two_has_dedicated_window_and_headless_paths(self):
        result = subprocess.run(
            self.command + ["--selected-two"], env=self.env,
            capture_output=True, text=True, check=True, timeout=3,
        )
        self.assertEqual(
            result.stdout.splitlines()[1:],
            ["--headless-two", str(self.root / "desktop/debug/t3-native-desktop")],
        )
        result = subprocess.run(
            [arg for arg in self.command if arg != "--headless"] + ["--selected-two"],
            env={**self.env, "DISPLAY": ":999"}, capture_output=True, text=True, timeout=3,
        )
        self.assertEqual(result.returncode, 0)
        self.assertEqual(
            result.stdout.splitlines()[1:],
            ["--window-two", str(self.root / "desktop/debug/t3-native-desktop")],
        )
        self.assertFalse((self.root / "server.pid").exists())

    def test_selected_second_stop_uses_only_its_dedicated_modes(self):
        desktop = str(self.root / "desktop/debug/t3-native-desktop")
        for command, expected in (
            (self.command, "--headless-second-stop"),
            ([arg for arg in self.command if arg != "--headless"], "--window-second-stop"),
        ):
            result = subprocess.run(
                command + ["--selected-two-stop"], env={**self.env, "DISPLAY": ":999"},
                capture_output=True, text=True, check=True, timeout=3,
            )
            self.assertEqual(result.stdout.splitlines()[1:], [expected, desktop])
        mixed = subprocess.run(
            self.command + ["--selected-two", "--selected-two-stop"],
            env=self.env, capture_output=True, timeout=3,
        )
        self.assertEqual(mixed.returncode, 2)
        self.assertFalse((self.root / "server.pid").exists())

    def test_archive_modes_pass_one_literal_absolute_path(self):
        expected_desktop = self.root / "desktop/debug/t3-native-desktop"
        archive = self.root / "preview = one"
        for option, expected in (
            ("--archive-save", "--headless-save-original-transcript"),
            ("--archive-save-two", "--headless-save-original-transcript-two"),
            ("--archive-open", "--headless-open-original-transcript"),
        ):
            result = subprocess.run(
                self.command + [f"{option}={archive}"], env=self.env,
                capture_output=True, text=True, check=True, timeout=3,
            )
            self.assertEqual(result.stdout.splitlines()[1:],
                             [expected, str(archive), str(expected_desktop)])
            self.assertFalse((self.root / "server.pid").exists())

    def test_archive_modes_refuse_relative_paths_and_mixed_modes(self):
        for options in (
            ["--archive-save=relative"], ["--archive-save-two=relative"], ["--archive-open="],
            [f"--archive-save-two={self.root}", f"--archive-save={self.root}"],
            [f"--archive-save={self.root}", f"--archive-open={self.root}"],
            ["--original-reopen", f"--archive-open={self.root}"],
        ):
            result = subprocess.run(
                self.command + options, env=self.env, capture_output=True, timeout=3,
            )
            self.assertEqual(result.returncode, 2)
            self.assertFalse((self.root / "server.pid").exists())

    def test_two_turn_archive_requires_explicit_headless_mode(self):
        command = [arg for arg in self.command if arg != "--headless"]
        result = subprocess.run(
            command + [f"--archive-save-two={self.root / 'new'}"],
            env={**self.env, "DISPLAY": ":999"},
            capture_output=True, text=True, timeout=3,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("requires --headless", result.stderr)
        self.assertFalse((self.root / "server.pid").exists())

    def test_original_modes_refuse_conflicting_modes(self):
        for conflicting in ("--app", "--read-only", "--appearance=light", "--original-reopen"):
            result = subprocess.run(
                self.command + ["--original-chat", conflicting],
                env=self.env, capture_output=True, timeout=3,
            )
            self.assertEqual(result.returncode, 2)
            self.assertFalse((self.root / "server.pid").exists())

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

    def test_read_only_headless_never_grants_write_modes(self):
        # Option order must not select the wrong native client.
        self.command.insert(2, "--read-only")
        status, out, err = self.run_launcher(HARNESS_READ_ONLY="1")
        self.assertEqual((status, err), (0, ""))
        self.assertIn("read-only sample thread", out)
        self.assertNotIn(NONCE, out + err)
        self.assert_clean("server.pid", "desktop.pid")

    def test_app_shell_uses_only_read_fixture_and_keeps_appearance(self):
        self.command.remove("--headless")
        self.command += ["--appearance=light", "--app-screen=settings-appearance"]
        status, out, err = self.run_launcher(
            DISPLAY=":999", HARNESS_APP="1", HARNESS_APP_SCREEN="settings-appearance",
            HARNESS_APPEARANCE="light",
        )
        self.assertEqual((status, err), (0, ""))
        self.assertIn("read-only disposable server", out)
        self.assertNotIn(NONCE, out + err)
        self.assert_clean("server.pid", "desktop.pid")

    def test_app_defaults_to_shell_home(self):
        self.command.remove("--headless")
        self.command += ["--app"]
        status, out, err = self.run_launcher(DISPLAY=":999", HARNESS_APP="1")
        self.assertEqual((status, err), (0, ""))
        self.assertIn("read-only disposable server", out)
        self.assert_clean("server.pid", "desktop.pid")

    def test_app_shell_headless_checks_same_read_fixture(self):
        self.command += ["--app"]
        status, out, err = self.run_launcher(HARNESS_APP="1", HARNESS_CHECK_APP="1")
        self.assertEqual((status, err), (0, ""))
        self.assertIn("read-only disposable server", out)
        self.assert_clean("server.pid", "desktop.pid")

    def test_bad_app_screen_does_not_start_children(self):
        for option in ["--app-screen=../unsafe", "--app-screen="]:
            self.command.append(option)
            status, _, err = self.run_launcher()
            self.assertEqual(status, 2)
            self.assertIn("screen ID", err)
            self.assertFalse((self.root / "server.pid").exists())
            self.assertFalse((self.root / "desktop.pid").exists())
            self.assert_clean()
            self.command.pop()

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
