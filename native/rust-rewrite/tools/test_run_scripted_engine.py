"""Check the scripted-engine launcher without building or running the example.

Run from native/rust-rewrite:
    python3 -B -m unittest discover -s tools -p test_run_scripted_engine.py
"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


LAUNCHER = Path(__file__).resolve().with_name("run_scripted_engine.sh")
BASH = shutil.which("bash")
STUB = """#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

with Path(os.environ["SCRIPTED_ENGINE_CARGO_LOG"]).open("a", encoding="utf-8") as log:
    log.write(json.dumps({"args": sys.argv[1:], "cwd": os.getcwd()}) + "\\n")
sys.exit(int(os.environ.get("SCRIPTED_ENGINE_CARGO_STATUS", "0")))
"""


@unittest.skipUnless(os.name == "posix" and BASH, "the launcher requires Bash")
class ScriptedEngineLauncherTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="t3-scripted-engine-test-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        bin_path = self.root / "bin"
        bin_path.mkdir()
        cargo = bin_path / "cargo"
        cargo.write_text(STUB, encoding="utf-8")
        cargo.chmod(0o700)
        self.log = self.root / "cargo.jsonl"
        self.env = {
            **os.environ,
            "PATH": f"{bin_path}{os.pathsep}{os.environ.get('PATH', '')}",
            "SCRIPTED_ENGINE_CARGO_LOG": str(self.log),
        }
        self.env.pop("BASH_ENV", None)
        self.env.pop("SCRIPTED_ENGINE_CARGO_STATUS", None)

    def invoke(self, *args, **extra_env):
        self.log.unlink(missing_ok=True)
        return subprocess.run(
            [BASH, str(LAUNCHER), *args],
            cwd=self.root,
            env={**self.env, **extra_env},
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )

    def assert_cargo(self, *, offline=False):
        calls = [
            json.loads(line) for line in self.log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(len(calls), 1)
        args = calls[0]["args"]
        self.assertEqual(args[0:1], ["run"])
        self.assertNotIn("--", args, "must not pass any arguments to the example")
        options = []
        index = 1
        while index < len(args):
            if args[index] in {"-p", "--example"}:
                self.assertLess(index + 1, len(args))
                options.append(tuple(args[index : index + 2]))
                index += 2
            else:
                options.append(args[index])
                index += 1

        expected = ["--locked", ("-p", "t3-native-server"), ("--example", "scripted_engine")]
        if offline:
            expected.append("--offline")
        self.assertCountEqual(options, expected)
        self.assertEqual(Path(calls[0]["cwd"]).resolve(), LAUNCHER.parent.parent)

    def test_dispatches_only_the_fixed_example_from_another_directory(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_cargo()

    def test_offline_is_a_cargo_option_not_an_example_argument(self):
        result = self.invoke("--offline")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_cargo(offline=True)

    def test_help_does_not_invoke_cargo(self):
        result = self.invoke("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.strip())
        self.assertFalse(self.log.exists())

    def test_rejects_all_other_forms_without_invoking_cargo(self):
        for args in (
            ("",),
            ("-h",),
            ("workspace",),
            ("--example", "another_example"),
            ("--manifest-path", "another/Cargo.toml"),
            ("--", "--offline"),
            ("--offline=",),
            ("--offline", "--offline"),
            ("--help", "--help"),
            ("--help", "--offline"),
            ("--offline", "--help"),
            ("--offline", "extra"),
            ("--help", "extra"),
        ):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.log.exists())

    def test_cargo_failure_reaches_the_caller(self):
        result = self.invoke(SCRIPTED_ENGINE_CARGO_STATUS="7")
        self.assertEqual(result.returncode, 7)
        self.assert_cargo()


if __name__ == "__main__":
    unittest.main()
