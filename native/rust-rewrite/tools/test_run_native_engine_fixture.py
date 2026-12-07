"""Exercise the fixed launcher with disposable shell stubs and no Rust builds."""

import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import unittest


LAUNCHER = Path(__file__).resolve().with_name("run_native_engine_fixture.sh")
BASH = shutil.which("bash")
REPORT = b'{"format":"t3-scripted-engine-v1","reply":"Hello, fixture."}\n'
REQUEST = b'{"format":"t3-scripted-engine-request-v1","prompt":"Say hello"}\n'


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
        self.request_payload = self.root / "request-bytes"
        self.request_payload.write_bytes(REQUEST)
        self.read_request = self.root / "engine-stdin"
        self.stub(
            self.root / "bin/cargo",
            """printf 'cargo[%s] %s\n' "$CARGO_TARGET_DIR" "$*" >> "$LOG"
exit "${BUILD_STATUS:-0}"
""",
        )
        self.stub(
            self.server / "debug/examples/scripted_engine",
            """printf 'example %s\n' "$*" >> "$LOG"
if [ "$1" = "--request-wire" ]; then
    for exchange in "$TMPDIR"/t3-engine-pipes.*; do
        [ -p "$exchange/request" ] && [ -p "$exchange/response" ] || exit 99
    done
    IFS= read -r request || exit 0
    printf '%s\n' "$request" > "$READ_REQUEST"
    if [ "${KEEP_PRODUCER_BUSY:-0}" = 1 ]; then
        exec sleep 30
    fi
fi
cat "$PAYLOAD"
exit "${PRODUCER_STATUS:-0}"
""",
        )
        self.stub(
            self.desktop / "debug/t3-native-desktop",
            """printf 'desktop %s\n' "$*" >> "$LOG"
if [ "$1" = "--interactive-scripted-engine-fixture" ]; then
    if [ "${CLOSE_WITHOUT_SEND:-0}" = 1 ]; then exit 0; fi
    cat "$REQUEST_PAYLOAD"
    if [ "${DESKTOP_STATUS:-0}" != 0 ]; then
        if [ "${KEEP_PRODUCER_BUSY:-0}" = 1 ]; then
            while [ ! -s "$READ_REQUEST" ]; do sleep 0.01; done
        fi
        exit "$DESKTOP_STATUS"
    fi
    cat > "$RECEIVED"
    if [ "${2:-}" = "--headless" ]; then printf 'native fixture reply\n' >&2; fi
else
    cat > "$RECEIVED"
fi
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
            "REQUEST_PAYLOAD": str(self.request_payload),
            "READ_REQUEST": str(self.read_request),
        }
        for key in (
            "BASH_ENV", "ENV", "BUILD_STATUS", "PRODUCER_STATUS", "DESKTOP_STATUS",
            "KEEP_PRODUCER_BUSY", "CLOSE_WITHOUT_SEND",
        ):
            self.env.pop(key, None)

    def stub(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
        path.chmod(0o700)

    def invoke(self, *args, **extra_env):
        self.log.unlink(missing_ok=True)
        self.received.unlink(missing_ok=True)
        self.read_request.unlink(missing_ok=True)
        process = subprocess.Popen(
            [BASH, str(LAUNCHER), *args],
            cwd=self.root,
            env={**self.env, **extra_env},
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            stdout, stderr = process.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            # Kill the launcher's whole test process group: a broken FIFO
            # handshake can leave both children waiting after the shell dies.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.communicate()
            raise
        self.assertEqual(list(self.tmp.iterdir()), [], "temporary transport was left behind")
        return subprocess.CompletedProcess(process.args, process.returncode, stdout, stderr)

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
            ("--interactive", "--interactive"),
            ("--interactive", "--help"),
            ("--help", "--headless"),
            ("--headless", "--help"),
        ):
            with self.subTest(args=args):
                self.assertEqual(self.invoke(*args).returncode, 2)
                self.assertEqual(self.calls(), [])

    def test_interactive_headless_builds_and_exchanges_exact_bytes(self):
        result = self.invoke("--interactive", "--headless", "--offline")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(calls[:2], self.build_calls(offline=True))
        # The two processes can log in either order after the FIFO opens.
        self.assertCountEqual(
            calls[2:],
            ["example --request-wire", "desktop --interactive-scripted-engine-fixture --headless"],
        )
        self.assertEqual(self.read_request.read_bytes(), REQUEST)
        self.assertEqual(self.received.read_bytes(), REPORT)
        self.assertEqual(result.stdout, b"")
        self.assertEqual(result.stderr, b"native fixture reply\n")

    def test_interactive_close_without_send_writes_no_request_or_report(self):
        result = self.invoke("--interactive", "--no-build", CLOSE_WITHOUT_SEND="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(
            self.calls(), ["example --request-wire", "desktop --interactive-scripted-engine-fixture"],
        )
        self.assertFalse(self.read_request.exists())
        self.assertFalse(self.received.exists())
        self.assertEqual(result.stdout, b"")
        self.assertEqual(result.stderr, b"")

    def test_interactive_producer_failure_after_response_is_propagated(self):
        result = self.invoke("--interactive", "--no-build", PRODUCER_STATUS="7")
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertEqual(self.read_request.read_bytes(), REQUEST)
        self.assertEqual(self.received.read_bytes(), REPORT)

    def test_interactive_desktop_failure_reaps_busy_producer(self):
        result = self.invoke(
            "--interactive", "--no-build", DESKTOP_STATUS="9", KEEP_PRODUCER_BUSY="1",
        )
        self.assertEqual(result.returncode, 9, result.stderr)
        self.assertEqual(self.read_request.read_bytes(), REQUEST)
        self.assertFalse(self.received.exists())

    def test_interactive_stop_rejects_duplicates_and_mixed_modes(self):
        for modes in (
            ("--interactive-stop", "--interactive-stop"),
            ("--interactive-stop", "--interactive"),
            ("--interactive", "--interactive-stop"),
        ):
            with self.subTest(modes=modes):
                self.assertEqual(self.invoke(*modes).returncode, 2)
                self.assertEqual(self.calls(), [])

    def test_interactive_stop_exchanges_two_frames_or_closes_after_running(self):
        send = '{"format":"t3-scripted-stop-request-v1","action":"send"}'
        stop = '{"format":"t3-scripted-stop-request-v1","action":"stop"}'
        running = '{"format":"t3-scripted-stop-response-v1","stage":"running"}'
        interrupted = '{"format":"t3-scripted-stop-response-v1","stage":"interrupted"}'
        self.stub(
            self.server / "debug/examples/scripted_engine",
            r"""printf 'example %s\n' "$*" >> "$LOG"
[ "$#" -eq 1 ] && [ "$1" = --stop-session-wire ] || exit 90
set -- "$TMPDIR"/t3-engine-pipes.*/request
[ "$#" -eq 1 ] && [ -p "$1" ] && [ -p "${1%/*}/response" ] || exit 91
[ "$(find "${1%/*}" -type d -perm 700 -print)" = "${1%/*}" ] || exit 92
for fifo in "$1" "${1%/*}/response"; do
    [ "$(find "$fifo" -type p -perm 600 -print)" = "$fifo" ] || exit 93
done
IFS= read -r request && [ "$request" = "$SEND_FRAME" ] || exit 94
printf '%s\n' "$request" > "$READ_REQUEST"
printf '%s\n' "$RUNNING_FRAME"
if ! IFS= read -r request; then exit 0; fi
[ "$request" = "$STOP_FRAME" ] || exit 95
printf '%s\n' "$request" >> "$READ_REQUEST"
printf '%s\n' "$INTERRUPTED_FRAME"
""",
        )
        self.stub(
            self.desktop / "debug/t3-native-desktop",
            r"""printf 'desktop %s\n' "$*" >> "$LOG"
[ "$1" = --interactive-stop-scripted-engine-fixture ] || exit 96
printf '%s\n' "$SEND_FRAME"
IFS= read -r response && [ "$response" = "$RUNNING_FRAME" ] || exit 97
printf '%s\n' "$response" > "$RECEIVED"
if [ "$CLOSE_AFTER_RUNNING" = 1 ]; then exit 0; fi
printf '%s\n' "$STOP_FRAME"
IFS= read -r response && [ "$response" = "$INTERRUPTED_FRAME" ] || exit 98
printf '%s\n' "$response" >> "$RECEIVED"
""",
        )
        for close in (False, True):
            with self.subTest(close_after_running=close):
                args = ("--no-build",) if close else ("--headless", "--offline")
                result = self.invoke(
                    "--interactive-stop", *args,
                    SEND_FRAME=send, STOP_FRAME=stop,
                    RUNNING_FRAME=running, INTERRUPTED_FRAME=interrupted,
                    CLOSE_AFTER_RUNNING=str(int(close)),
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = self.calls()
                if not close:
                    self.assertEqual(calls[:2], self.build_calls(offline=True))
                    calls = calls[2:]
                desktop = "desktop --interactive-stop-scripted-engine-fixture"
                self.assertCountEqual(
                    calls, ["example --stop-session-wire", desktop + ("" if close else " --headless")]
                )
                expected_requests = [send] if close else [send, stop]
                expected_responses = [running] if close else [running, interrupted]
                self.assertEqual(self.read_request.read_bytes(), ("\n".join(expected_requests) + "\n").encode())
                self.assertEqual(self.received.read_bytes(), ("\n".join(expected_responses) + "\n").encode())
                self.assertEqual(result.stdout, b"")
                self.assertEqual(result.stderr, b"")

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
