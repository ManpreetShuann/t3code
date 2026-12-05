"""Check the native chat's opt-in local Files panel with disposable Linux files."""
import argparse
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import tempfile

from smoke_local_workspace import TOKEN_ENV, clean_env

MARKER = "Read approved local workspace files alongside the native test chat."
BANNER = "T3 native preview: disposable chat and a separate read-only approved file view."
APPROVED = "src/approved source.rs"
OMITTED = "src/private-only.txt"
SECRET_SHAPE = re.compile(r"(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])")


def run(args, env):
    # Allow the smoke only enough time for the launcher's
    # readiness and cleanup bounds. Reap the new process group on timeout so
    # a regression cannot leave either disposable listener behind.
    with subprocess.Popen(
        args, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        start_new_session=True,
    ) as child:
        try:
            stdout, stderr = child.communicate(timeout=25)
        except subprocess.TimeoutExpired:
            try:
                child.send_signal(signal.SIGTERM)
                child.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.communicate(timeout=5)
            raise AssertionError("Disposable launcher exceeded its deadline.") from None
    return child.returncode, stdout, stderr


def check(server, desktop):
    server, desktop = server.resolve(), desktop.resolve()
    if ((server.parent.name, server.name) != ("debug", "t3-native-server")
            or (desktop.parent.name, desktop.name) != ("debug", "t3-native-desktop")):
        raise AssertionError("Smoke requires the launcher's Cargo debug layout.")
    launcher = Path(__file__).resolve().with_name("run_approved_files_chat.sh")
    env = clean_env()
    # Give the launcher disposable caller credentials, which it must ignore.
    inherited_nonce, inherited_bearer = secrets.token_hex(32), secrets.token_hex(32)
    approved_text = "approved-cafe-" + secrets.token_hex(10)
    omitted_text = "unapproved-private-" + secrets.token_hex(10)
    with tempfile.TemporaryDirectory(prefix="t3-approved-chat-smoke-") as temp:
        area = Path(temp).resolve()
        root = area / "generated-project"
        (root / "src").mkdir(parents=True)
        (root / APPROVED).write_text(approved_text + "\n", encoding="utf-8")
        (root / OMITTED).write_text(omitted_text + "\n", encoding="utf-8")
        (root / "src" / "binary-content.rs").write_bytes(b"\xff")
        scratch = area / "launcher-scratch"
        scratch.mkdir()
        env.update(
            CARGO_TARGET_DIR=str(server.parent.parent),
            T3_DESKTOP_TARGET_DIR=str(desktop.parent.parent),
            TMPDIR=str(scratch),
            T3_NATIVE_DESKTOP_BOOTSTRAP=inherited_nonce,
        )
        env[TOKEN_ENV] = inherited_bearer

        def check_output(output):
            for value in (str(area), APPROVED, OMITTED, approved_text, omitted_text):
                assert value not in output, "Combined preview leaked workspace information."
            assert not SECRET_SHAPE.search(output), "Combined preview leaked a credential."
            assert "t3_native_" not in output, "Combined preview leaked a session."

        invocation = ["bash", launcher, "--headless", "--no-build", "--appearance=system"]
        for mode in ([], ["--read-only"]):
            rc, stdout, stderr = run([*invocation, *mode, root, APPROVED], env)
            check_output(stdout + stderr)
            assert rc == 0, "Disposable chat and approved-file launch failed."
            assert stdout.splitlines() == [BANNER, MARKER] and not stderr
            assert not list(scratch.iterdir()), "Combined launcher left disposable state."

        for rejected in ("../src/private-only.txt", str(root / OMITTED), "src/binary-content.rs"):
            rc, stdout, stderr = run([*invocation, root, rejected], env)
            check_output(stdout + stderr)
            assert rc != 0 and MARKER not in stdout, "Invalid workspace approval did not fail."
            assert rejected not in stdout + stderr, "Failed approval exposed the rejected path."
            assert not list(scratch.iterdir()), "Rejected launch left disposable state."

        # These are parser/startup rejections; neither of the origins should
        # be used, even if the supplied bootstrap nonce looks legitimate.
        direct = [desktop, "--server", "127.0.0.1:1", "--check-approved-files-chat"]
        missing_bearer = {name: value for name, value in env.items() if name != TOKEN_ENV}
        valid_origins = [*direct, "--approved-files-server", "http://127.0.0.1:2"]
        invalid_origin = "Use an exact numeric http:// loopback origin"
        for args, effective, expected in (
            (direct, env, "--approved-files-server"),
            ([*direct, "--approved-files-server", "http://127.0.0.1:1"], env,
             "Use separate listeners"),
            ([*direct, "--approved-files-server", "http://192.0.2.1:1234"], env, invalid_origin),
            ([*direct, "--approved-files-server", "http://localhost:1234"], env, invalid_origin),
            ([*direct, "--approved-files-server", "http://127.0.0.1:2/"], env, invalid_origin),
            (valid_origins, missing_bearer, "A local workspace token is required."),
            (valid_origins, {**env, TOKEN_ENV: inherited_nonce},
             "Use a separate credential for approved Files."),
        ):
            rc, stdout, stderr = run(args, effective)
            check_output(stdout + stderr)
            assert rc != 0 and not stdout, "Invalid combined configuration did not fail."
            assert expected in stderr, "Combined configuration failed for the wrong reason."

        assert (root / APPROVED).read_text(encoding="utf-8") == approved_text + "\n"
        assert (root / OMITTED).read_text(encoding="utf-8") == omitted_text + "\n"
        assert {file.relative_to(root).as_posix() for file in root.rglob("*")} == {
            "src", APPROVED, OMITTED, "src/binary-content.rs",
        }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    inputs = parser.parse_args()
    check(inputs.server, inputs.desktop)
    print("Approved local Files and the native test chat passed combined loopback checks.")
