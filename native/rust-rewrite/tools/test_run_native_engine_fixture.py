"""Exercise the fixed launcher with disposable shell stubs and no Rust builds."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


LAUNCHER = Path(__file__).resolve().with_name("run_native_engine_fixture.sh")
BASH = shutil.which("bash")
REPORT = b'{"format":"t3-scripted-engine-v1","reply":"Hello, fixture."}\n'


@unittest.skipUnless(os.name == "posix" and BASH, "the launcher requires Bash")
class NativeEngineFixtureLauncherTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="t3-pipe-check-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.server = self.root / "server build"
        self.desktop = self.root / "desktop build"
        self.tmp = self.root / "tmp"
        self.tmp.mkdir()
        self.log = self.root / "invocations"
        self.payload = self.root / "producer-bytes"
        self.payload.write_bytes(REPORT)
        self.received = self.root / "desktop-stdin"
        self.stub(
            self.root / "bin/cargo",
            """printf 'cargo[%s] %s\n' "$CARGO_TARGET_DIR" "$*" >> "$LOG"
exit "${BUILD_STATUS:-0}"
""",
        )
        self.stub(
            self.server / "debug/examples/scripted_engine",
            """printf 'example %s\n' "$*" >> "$LOG"
cat "$PAYLOAD"
exit "${PRODUCER_STATUS:-0}"
""",
        )
        self.stub(
            self.desktop / "debug/t3-native-desktop",
            """printf 'desktop %s\n' "$*" >> "$LOG"
cat > "$RECEIVED"
""",
        )
        self.env = {
            **os.environ,
            "PATH": f"{self.root / 'bin'}{os.pathsep}{os.defpath}",
            "CARGO_TARGET_DIR": str(self.server),
            "T3_DESKTOP_TARGET_DIR": str(self.desktop),
            "TMPDIR": str(self.tmp),
            "LOG": str(self.log),
            "PAYLOAD": str(self.payload),
            "RECEIVED": str(self.received),
        }
        for key in ("BASH_ENV", "ENV", "BUILD_STATUS", "PRODUCER_STATUS"):
            self.env.pop(key, None)

    def stub(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
        path.chmod(0o700)

    def invoke(self, *args, **extra_env):
        self.log.unlink(missing_ok=True)
        self.received.unlink(missing_ok=True)
        result = subprocess.run(
            [BASH, str(LAUNCHER), *args],
            cwd=self.root,
            env={**self.env, **extra_env},
            capture_output=True,
            timeout=5,
            check=False,
        )
        self.assertEqual(list(self.tmp.iterdir()), [], "temporary report was left behind")
        return result

    def calls(self):
        if not self.log.exists():
            return []
        return self.log.read_text(encoding="utf-8").splitlines()

    def build_calls(self, offline=False):
        suffix = " --offline" if offline else ""
        return [
            f"cargo[{self.server}] build --locked -p t3-native-server "
            f"--example scripted_engine{suffix}",
            f"cargo[{self.desktop}] build --locked --manifest-path desktop/Cargo.toml{suffix}",
        ]

    def test_default_builds_only_fixed_targets_and_hands_off_exact_bytes(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.calls(),
            self.build_calls() + ["example --wire-report", "desktop --scripted-engine-fixture"],
        )
        self.assertEqual(self.received.read_bytes(), REPORT)

    def test_offline_and_headless_are_scoped_to_the_correct_commands(self):
        result = self.invoke("--headless", "--offline")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.calls(),
            self.build_calls(offline=True)
            + ["example --wire-report", "desktop --scripted-engine-fixture --headless"],
        )
        self.assertEqual(self.received.read_bytes(), REPORT)

    def test_all_three_distinct_options_can_be_used_without_building(self):
        result = self.invoke("--offline", "--no-build", "--headless")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.calls(),
            ["example --wire-report", "desktop --scripted-engine-fixture --headless"],
        )
        self.assertEqual(self.received.read_bytes(), REPORT)

    def test_help_and_invalid_invocations_start_nothing(self):
        result = self.invoke("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"Usage:", result.stdout)
        self.assertEqual(self.calls(), [])
        for args in (
            ("",),
            ("--", "--offline"),
            ("--offline=",),
            ("--state-dir", str(self.root)),
            ("--offline", "--offline"),
            ("--headless", "--headless"),
            ("--no-build", "--no-build"),
            ("--help", "--headless"),
            ("--headless", "--help"),
        ):
            with self.subTest(args=args):
                self.assertEqual(self.invoke(*args).returncode, 2)
                self.assertEqual(self.calls(), [])

    def test_relative_targets_are_not_accepted(self):
        for name in ("CARGO_TARGET_DIR", "T3_DESKTOP_TARGET_DIR"):
            with self.subTest(name=name):
                result = self.invoke("--no-build", **{name: "relative"})
                self.assertEqual(result.returncode, 2)
                self.assertEqual(self.calls(), [])

    def test_producer_failure_stops_even_after_writing_a_complete_report(self):
        result = self.invoke("--no-build", PRODUCER_STATUS="7")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls(), ["example --wire-report"])
        self.assertFalse(self.received.exists())

    def test_empty_or_oversized_report_never_reaches_the_desktop(self):
        for payload in (b"", b"x" * 1025):
            with self.subTest(size=len(payload)):
                self.payload.write_bytes(payload)
                self.assertNotEqual(self.invoke("--no-build").returncode, 0)
                self.assertEqual(self.calls(), ["example --wire-report"])
                self.assertFalse(self.received.exists())


if __name__ == "__main__":
    unittest.main()
