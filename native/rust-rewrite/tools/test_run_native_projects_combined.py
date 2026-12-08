"""Exercise the combined native preview launcher using local process stubs only."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


LAUNCHER = Path(__file__).resolve().with_name("run_native_projects.sh")
BASH = shutil.which("bash")
RECEIPT = "Native combined composer and approved Files verified."


@unittest.skipUnless(os.name == "posix" and BASH, "the launcher requires Bash and POSIX tools")
class NativeProjectsCombinedLauncherTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="test-t3-combined-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.project = self.root / "approved = project"
        self.project.mkdir()
        self.name = "README = literal.md"
        (self.project / self.name).write_text("generated text\n", encoding="utf-8")
        for rel in ("bin", "server/debug", "desktop/debug", "scratch"):
            (self.root / rel).mkdir(parents=True)
        self.stub("bin/uname", "#!/bin/sh\nprintf '%s\\n' Linux\n")
        self.stub("bin/openssl", """#!/bin/sh
path="$HARNESS_ROOT/nonce-issued"
if [ ! -e "$path" ]; then
    : > "$path"
    printf '%064d\\n' 1
else
    printf '%064d\\n' 2
fi
""")
        self.stub("server/debug/t3-native-server", f"#!{sys.executable}\n" + r'''
import json, os, sys, time
from pathlib import Path
root = Path(os.environ["HARNESS_ROOT"])
args = sys.argv[1:]
environment = [os.getenv("T3_NATIVE_DESKTOP_BOOTSTRAP"), os.getenv("T3_NATIVE_WORKSPACE_TOKEN")]
if len(args) > 2 and args[2].startswith("--workspace-root="):
    (root / "files.json").write_text(json.dumps([args, environment]), encoding="utf-8")
    print("Workspace listening on 127.0.0.1:36302", flush=True)
else:
    (root / "composer.json").write_text(json.dumps([args, environment]), encoding="utf-8")
    port = "36302" if os.getenv("HARNESS_SAME_LISTENER") else "36301"
    print(f"Listening on http://127.0.0.1:{port} (ACP wire two-turn project composer, loopback only)", flush=True)
while True:
    time.sleep(10)
''')
        self.stub("desktop/debug/t3-native-desktop", f"#!{sys.executable}\n" + r'''
import json, os, sys
from pathlib import Path
root = Path(os.environ["HARNESS_ROOT"])
environment = [os.getenv("T3_NATIVE_DESKTOP_BOOTSTRAP"), os.getenv("T3_NATIVE_WORKSPACE_TOKEN")]
(root / "desktop.json").write_text(json.dumps([sys.argv[1:], environment]), encoding="utf-8")
print("untrusted path and body MUST stay private")
if not os.getenv("HARNESS_MISSING_RECEIPT"):
    print("Native combined composer and approved Files verified.")
if os.getenv("HARNESS_DUPLICATE_RECEIPT"):
    print("Native combined composer and approved Files verified.")
sys.exit(int(os.environ.get("HARNESS_EXIT", "0")))
''')
        self.env = {
            **os.environ,
            "PATH": f"{self.root / 'bin'}{os.pathsep}{os.defpath}",
            "CARGO_TARGET_DIR": str(self.root / "server"),
            "T3_DESKTOP_TARGET_DIR": str(self.root / "desktop"),
            "TMPDIR": str(self.root / "scratch"),
            "HARNESS_ROOT": str(self.root),
            "T3_NATIVE_DESKTOP_BOOTSTRAP": "do not inherit",
            "T3_NATIVE_WORKSPACE_TOKEN": "do not inherit",
        }
        for key in ("BASH_ENV", "ENV", "HARNESS_EXIT", "HARNESS_SAME_LISTENER",
                    "HARNESS_MISSING_RECEIPT", "HARNESS_DUPLICATE_RECEIPT"):
            self.env.pop(key, None)

    def stub(self, path, body):
        path = self.root / path
        path.write_text(body, encoding="utf-8")
        path.chmod(0o700)

    def invoke(self, *args, **env):
        for name in ("composer.json", "files.json", "desktop.json", "nonce-issued"):
            (self.root / name).unlink(missing_ok=True)
        result = subprocess.run(
            [BASH, str(LAUNCHER), "--no-build", *args],
            cwd=self.root, env={**self.env, **env}, capture_output=True, text=True, timeout=15,
        )
        self.assertEqual(list((self.root / "scratch").iterdir()), [])
        return result

    @property
    def manifest(self):
        return ("--approved-files", str(self.project), self.name)

    def test_combined_uses_only_separate_scoped_services_and_fixed_receipt(self):
        result = self.invoke("--headless", "--wire-two-with-approved-files", *self.manifest)
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertEqual(result.stdout.splitlines()[-1], RECEIPT)
        self.assertNotIn("MUST stay private", result.stdout)
        self.assertNotIn(self.name, result.stdout)
        composer = json.loads((self.root / "composer.json").read_text(encoding="utf-8"))
        files = json.loads((self.root / "files.json").read_text(encoding="utf-8"))
        desktop = json.loads((self.root / "desktop.json").read_text(encoding="utf-8"))
        self.assertEqual(composer, [
            ["--listen", "127.0.0.1:0", "--enable-wire-two-project-composer"],
            ["0" * 63 + "1", None],
        ])
        self.assertEqual(files, [
            ["--listen", "127.0.0.1:0", f"--workspace-root={self.project}",
             f"--workspace-file={self.name}"],
            [None, "0" * 63 + "2"],
        ])
        self.assertEqual(desktop, [
            ["--server", "127.0.0.1:36301", "--approved-files-server", "http://127.0.0.1:36302",
             "--check-native-project-wire-two-approved-files", "--private-native-wire-two-approved-files"],
            ["0" * 63 + "1", "0" * 63 + "2"],
        ])

    def test_combined_window_keeps_native_mode_and_does_not_relay_logs(self):
        result = self.invoke("--wire-two-with-approved-files", *self.manifest, DISPLAY=":123")
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertNotIn(RECEIPT, result.stdout)
        self.assertNotIn("MUST stay private", result.stdout)
        args, _ = json.loads((self.root / "desktop.json").read_text(encoding="utf-8"))
        self.assertEqual(args[-2:], ["--native-projects", "--private-native-wire-two-approved-files"])

    def test_existing_wire_two_mode_does_not_gain_files(self):
        result = self.invoke("--headless", "--wire-two-composer")
        self.assertEqual(result.returncode, 0)
        self.assertFalse((self.root / "files.json").exists())
        args, env = json.loads((self.root / "desktop.json").read_text(encoding="utf-8"))
        self.assertEqual(args, ["--server", "127.0.0.1:36301", "--check-native-project-wire-two-run"])
        self.assertEqual(env, ["0" * 63 + "1", None])

    def test_fails_closed_before_launch_for_missing_or_conflicting_scope(self):
        mode = ("--wire-two-with-approved-files",)
        for options in (
            mode, (*mode, *mode, *self.manifest), (*mode, *self.manifest, "second.txt"),
            (*mode, "--wire-two-composer", *self.manifest),
            ("--wire-two-composer", *self.manifest),
            (*mode, "--wire-stream-composer", *self.manifest),
            (*mode, "--git-index", *self.manifest),
            (*mode, "--approved-files-git-compare", *self.manifest),
            (*mode, "--state-dir", str(self.root), *self.manifest),
        ):
            with self.subTest(options=options):
                result = self.invoke("--headless", *options)
                self.assertEqual(result.returncode, 2)
                self.assertFalse((self.root / "nonce-issued").exists())

    def test_a_missing_duplicate_or_failed_receipt_is_not_success(self):
        for env in ({"HARNESS_MISSING_RECEIPT": "1"}, {"HARNESS_DUPLICATE_RECEIPT": "1"},
                    {"HARNESS_EXIT": "7"}):
            with self.subTest(env=env):
                result = self.invoke("--headless", "--wire-two-with-approved-files", *self.manifest, **env)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn(RECEIPT, result.stdout)
                self.assertNotIn("MUST stay private", result.stdout + result.stderr)

    def test_a_shared_listener_never_starts_desktop(self):
        result = self.invoke("--headless", "--wire-two-with-approved-files", *self.manifest, HARNESS_SAME_LISTENER="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "desktop.json").exists())
