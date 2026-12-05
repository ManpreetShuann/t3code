"""Verify the opt-in Rust workspace against files created only by this smoke."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import selectors
import subprocess
import sys
import tempfile
import time

TOKEN_ENV = "T3_NATIVE_WORKSPACE_TOKEN"
TREE = "/api/native-workspace/tree"
PREVIEW = "/api/native-workspace/preview"
APPROVED = "src/main.rs"
UNAPPROVED = "src/other.txt"
CONTENT = "fn main() {\n    println!(\"workspace smoke: café\");\n}\n"
PRIVATE = "unapproved workspace smoke file\n"
HEADLESS_OK = "Read approved local workspace files through the native client."
READY = re.compile(r"(?m)^Workspace listening on (?:http://)?(127\.0\.0\.1:\d{1,5})\r?$")
DEFAULT_READY = re.compile(r"(?m)^Listening on http://(127\.0\.0\.1:\d{1,5}) [^\r\n]+\r?$")
TIMEOUT = 10
RESPONSE_LIMIT = 65_536


def clean_env():
    env = os.environ.copy()
    for name in (TOKEN_ENV, "T3_NATIVE_DESKTOP_BOOTSTRAP", "T3_NATIVE_DESKTOP_READINESS_SECRET",
                 "T3_NATIVE_TEST_ACP_CHAT"):
        env.pop(name, None)
    return env


def no_leak(output, token, root):
    assert token not in output, "Workspace token leaked."
    assert str(root) not in output, "Workspace root leaked."
    assert PRIVATE.strip() not in output, "Unapproved workspace content leaked."


@contextmanager
def listener(args, env, pattern, token, root):
    with subprocess.Popen(args, cwd=root.parent, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        buffers = {proc.stdout: b"", proc.stderr: b""}
        try:
            with selectors.DefaultSelector() as selector:
                for stream in buffers:
                    selector.register(stream, selectors.EVENT_READ)
                deadline = time.monotonic() + TIMEOUT
                address = None
                while address is None and time.monotonic() < deadline:
                    if not selector.get_map():
                        break
                    for key, _ in selector.select(max(0, deadline - time.monotonic())):
                        chunk = os.read(key.fd, 4096)
                        if not chunk:
                            selector.unregister(key.fileobj)
                            continue
                        buffers[key.fileobj] += chunk
                        assert len(buffers[key.fileobj]) <= 8192, "Excessive server output."
                        decoded = buffers[key.fileobj].decode("utf-8", errors="replace")
                        match = pattern.search(decoded)
                        if match and decoded[match.end():].startswith("\n"):
                            address = match.group(1)
            assert address, "Disposable listener did not report readiness."
            yield address
        finally:
            if proc.poll() is None:
                proc.terminate()
            try:
                stdout, stderr = proc.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                stdout, stderr = proc.communicate(timeout=5)
            for output in (buffers[proc.stdout] + stdout, buffers[proc.stderr] + stderr):
                no_leak(output.decode("utf-8", errors="replace"), token, root)


def request(address, path, token, root, headers=None, method="GET"):
    with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
        conn.request(method, path, headers=headers or {})
        response = conn.getresponse()
        body = response.read(RESPONSE_LIMIT + 1)
        assert len(body) <= RESPONSE_LIMIT, "Workspace response exceeded smoke cap."
        no_leak(body.decode("utf-8", errors="replace"), token, root)
        for _, value in response.getheaders():
            no_leak(value, token, root)
        return response.status, response.headers, body


def assert_code(result, expected):
    assert result[0] == expected, f"Expected HTTP {expected}, received {result[0]}."


def check_http(address, token, root):
    origin = f"http://{address}"
    bearer = {"Authorization": f"Bearer {token}"}
    local = {"Origin": origin}
    authorized = {**bearer, **local}
    preview = f"{PREVIEW}?path=src%2Fmain.rs"

    for path in (TREE, preview):
        assert_code(request(address, path, token, root, local), 401)
        assert_code(request(address, path, token, root, {**local, "Cookie": f"workspace={token}"}),
                    403)
        bad = {**local, "Authorization": f"Bearer {secrets.token_hex(32)}"}
        assert_code(request(address, path, token, root, bad), 401)
        for invalid in (
            bearer,
            {**bearer, "Origin": "https://example.invalid"},
            {**authorized, "Host": "localhost:" + address.split(":")[1]},
        ):
            assert_code(request(address, path, token, root, invalid), 403)
        status, headers, body = request(address, path, token, root, authorized)
        assert status == 200, f"Workspace read failed with HTTP {status}."
        assert headers["Content-Type"] == "application/json"
        assert headers["Cache-Control"] == "private, no-store"
        data = json.loads(body)
        if path == TREE:
            assert data == {"entries": [
                {"path": "src", "kind": "directory", "ignored": False},
                {"path": APPROVED, "kind": "file", "ignored": False},
            ]}
        else:
            assert data == {"path": APPROVED, "text": CONTENT, "diff": None}
        assert_code(request(address, path, token, root, authorized, method="POST"), 405)

    assert_code(request(address, f"{TREE}?format=json", token, root, authorized), 400)
    assert_code(request(address, PREVIEW, token, root, authorized), 400)
    for unapproved in (UNAPPROVED, "src", "src%2FMain.rs"):
        assert_code(request(address, f"{PREVIEW}?path={unapproved}", token, root, authorized),
                    404)

    for unrelated in ("/.well-known/t3/environment", "/api/native-test/workspace-tree",
                      "/api/auth/session", "/ws"):
        assert_code(request(address, unrelated, token, root, authorized), 404)


def check_failed_launch(args, env, token, root):
    result = subprocess.run(args, cwd=root.parent, env=env, capture_output=True, text=True, timeout=5)
    output = result.stdout + result.stderr
    no_leak(output, token, root)
    if invalid := env.get(TOKEN_ENV):
        assert invalid not in output, "Rejected token leaked."
    assert result.returncode != 0, "Invalid workspace launch was accepted."
    assert not READY.search(output), "Invalid workspace launch opened its listener."



def check_launcher(server, desktop, env, token, root):
    server, desktop = server.resolve(), desktop.resolve()
    if ((server.parent.name, server.name) != ("debug", "t3-native-server")
            or (desktop.parent.name, desktop.name) != ("debug", "t3-native-desktop")):
        return  # The launcher expects standard Cargo target layouts.
    launcher = Path(__file__).resolve().with_name("run_local_workspace.sh")
    scratch = root.parent / "launcher-temp"
    scratch.mkdir()
    result = subprocess.run(
        ["bash", launcher, "--headless", "--no-build", root, APPROVED],
        env={**env, "CARGO_TARGET_DIR": str(server.parent.parent),
             "T3_DESKTOP_TARGET_DIR": str(desktop.parent.parent), "TMPDIR": str(scratch)},
        capture_output=True, text=True, timeout=20,
    )
    output = result.stdout + result.stderr
    no_leak(output, token, root)
    assert APPROVED not in output and CONTENT.strip() not in output
    assert result.returncode == 0, "Headless workspace launcher failed."
    assert result.stdout.splitlines() == [HEADLESS_OK] and not result.stderr
    assert not list(scratch.iterdir()), "The workspace launcher left temporary state."

def check(server, desktop):
    env = clean_env()
    token = secrets.token_hex(32)
    auth_env = {**env, TOKEN_ENV: token}
    with tempfile.TemporaryDirectory(prefix="t3-workspace-smoke-") as temp:
        area = Path(temp).resolve()
        root = area / "sample"
        (root / "src").mkdir(parents=True)
        (root / APPROVED).write_text(CONTENT, encoding="utf-8")
        (root / UNAPPROVED).write_text(PRIVATE, encoding="utf-8")
        state = area / "state-not-used-by-workspace"
        args = [server.resolve(), "--listen", "127.0.0.1:0"]
        workspace = [*args, "--workspace-root", root, "--workspace-file", APPROVED]
        check_failed_launch(workspace, env, token, root)
        check_failed_launch(workspace, {**env, TOKEN_ENV: "not-a-token"}, token, root)
        check_failed_launch([*workspace, "--test-thread-fixture", "--state-dir", state],
                            auth_env, token, root)
        check_failed_launch(workspace,
                            {**auth_env, "T3_NATIVE_DESKTOP_BOOTSTRAP": secrets.token_hex(32)},
                            token, root)

        with listener(workspace, auth_env, READY, token, root) as address:
            check_http(address, token, root)
            if desktop is not None:
                result = subprocess.run([desktop.resolve(), "--server", address,
                                         "--check-local-workspace"], env=auth_env, text=True,
                                        capture_output=True, timeout=TIMEOUT)
                output = result.stdout + result.stderr
                no_leak(output, token, root)
                assert APPROVED not in output and CONTENT.strip() not in output
                assert result.returncode == 0, "Native workspace read failed."
                assert result.stdout.splitlines() == [HEADLESS_OK] and not result.stderr

            # The same approval refers to this exact relative identifier. It
            # must not return even a partial excerpt after content exceeds its
            # limit (or is no longer UTF-8 text).
            authorized = {"Origin": f"http://{address}", "Authorization": f"Bearer {token}"}
            for unsupported in (b"x" * (8 * 1024 + 1), b"\xff"):
                (root / APPROVED).write_bytes(unsupported)
                status, _, response = request(address, f"{PREVIEW}?path=src%2Fmain.rs",
                                              token, root, authorized)
                assert status == 422 and not response
            (root / APPROVED).write_text(CONTENT, encoding="utf-8")
        assert not state.exists()
        assert not (area / ".t3-native-state").exists()
        assert (root / APPROVED).read_text(encoding="utf-8") == CONTENT
        assert (root / UNAPPROVED).read_text(encoding="utf-8") == PRIVATE
        assert {path.relative_to(root).as_posix() for path in root.rglob("*")} == {
            "src", APPROVED, UNAPPROVED,
        }

        if desktop is not None:
            check_launcher(server, desktop, env, token, root)

        with listener([*args, "--state-dir", state], env, DEFAULT_READY, token, root) as address:
            for path in (TREE, f"{PREVIEW}?path=src%2Fmain.rs"):
                assert_code(request(address, path, token, root), 404)


if __name__ == "__main__":
    if not sys.platform.startswith("linux"):
        raise SystemExit("Workspace loopback smoke currently requires Linux.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path, nargs="?")
    options = parser.parse_args()
    check(options.server, options.desktop)
    print("Local workspace loopback smoke passed for approved disposable files.")
