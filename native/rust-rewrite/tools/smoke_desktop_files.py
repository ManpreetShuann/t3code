"""Check native Files metadata, content and diff over authenticated loopback."""
import argparse
from contextlib import closing
import http.client
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_native_thread import server_for

PREVIEW = "/api/native-test/workspace-preview"
README = {
    "path": "README.md",
    "text": "# Sample project\n\nPreview workspace for native T3 Code.\n",
    "diff": (
        "diff --git a/README.md b/README.md\n"
        "--- a/README.md\n"
        "+++ b/README.md\n"
        "@@ -1 +1,3 @@\n"
        " # Sample project\n"
        "+\n"
        "+Preview workspace for native T3 Code.\n"
    ),
}


def read(desktop, address, env):
    result = subprocess.run(
        [desktop.resolve(), "--server", address, "--check-test-files"],
        env=env, text=True, capture_output=True, timeout=12,
    )
    output = result.stdout + result.stderr
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in output
    assert "t3_native_" not in output
    return result


def check_preview(address, env, enabled):
    origin = f"http://{address}"
    readme_path = f"{PREVIEW}?path=README.md"

    def request(path, method="GET", body=None, headers=None):
        with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
            conn.request(method, path, body=body, headers=headers or {})
            response = conn.getresponse()
            payload = response.read(8193)
            assert len(payload) <= 8192
            assert response.getheader("Cache-Control") == "private, no-store"
            return response.status, response.headers, payload

    assert request(readme_path)[0] == (401 if enabled else 404)
    status, headers, payload = request(
        "/api/auth/browser-session",
        method="POST",
        body=json.dumps({"credential": env["T3_NATIVE_DESKTOP_BOOTSTRAP"]}),
        headers={"Content-Type": "application/json", "Origin": origin},
    )
    assert status == 200
    assert json.loads(payload)["scopes"] == ["orchestration:read"]
    cookie = {"Cookie": headers["Set-Cookie"].split(";", 1)[0]}
    if not enabled:
        assert request(readme_path, headers=cookie)[0] == 404
        return

    for bad_headers, expected in [
        ({"Cookie": "invalid=token"}, 401),
        ({**cookie, "Origin": "https://foreign.invalid"}, 403),
        ({**cookie, "Host": "localhost:" + address.rsplit(":", 1)[1]}, 403),
    ]:
        assert request(readme_path, headers=bad_headers)[0] == expected

    for accepted in (cookie, {**cookie, "Origin": origin}):
        status, headers, payload = request(readme_path, headers=accepted)
        assert status == 200 and headers["Content-Type"] == "application/json"
        assert json.loads(payload) == README

    status, _, payload = request(f"{PREVIEW}?path=src%2Flib.rs", headers=cookie)
    assert status == 200
    assert json.loads(payload) == {
        "path": "src/lib.rs",
        "text": "pub fn message() -> &'static str {\n    \"Hello from the sample project!\"\n}\n",
        "diff": None,
    }

    for malformed_path in (
        PREVIEW,
        f"{PREVIEW}?path=README.md&path=src%2Flib.rs",
        f"{PREVIEW}?path=README.md&format=raw",
        f"{PREVIEW}?path=%",
        f"{PREVIEW}?path=%FF",
        f"{PREVIEW}?path=README.md%0A",
    ):
        assert request(malformed_path, headers=cookie)[0] == 400

    for unavailable_path in ("unknown.txt", "src", "..%2FREADME.md", "%2FREADME.md", "readme.md"):
        status, _, payload = request(f"{PREVIEW}?path={unavailable_path}", headers=cookie)
        assert status == 404
        assert README["text"].encode() not in payload


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=False) as (address, env):
            remote = read(desktop, "192.0.2.1:443", env)
            assert remote.returncode == 2 and not remote.stdout
            assert "use a loopback socket with a nonzero port" in remote.stderr
            result = read(desktop, address, env)
            assert result.returncode == 1 and not result.stdout
            assert "Test workspace files are not enabled." in result.stderr
            assert not (Path(state) / "native-fixture.sqlite").exists()

        with server_for(server, state, fixture=True) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode == 0 and not result.stderr
            assert result.stdout.splitlines() == [
                "Read fixture Files metadata through the native client.",
                "Verified fixture file content and a unified diff through the native client.",
            ]
            reused = read(desktop, address, env)
            assert reused.returncode == 1 and not reused.stdout
            assert "Test sign-in failed" in reused.stderr

        # Use a fresh server/nonce so the route probes cannot consume the
        # one-time credential allocated for each native client's smoke above.
        for enabled in (False, True):
            with server_for(server, state, fixture=enabled) as (address, env):
                check_preview(address, env, enabled)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native Files metadata and preview verified for loopback, opt-in and one-time sign-in.")
