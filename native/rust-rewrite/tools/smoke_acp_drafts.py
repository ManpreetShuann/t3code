"""Check isolated ACP draft creation with no provider configured or launched."""
import argparse
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

PATH = "/api/native-test/acp-drafts"


@contextmanager
def server(binary, state, enabled, root):
    flags = ["--test-thread-fixture"]
    if enabled:
        flags.append("--test-acp-drafts")
    nonce = secrets.token_hex(32)
    child = subprocess.Popen(
        [str(binary.resolve()), "--listen", "127.0.0.1:0", "--state-dir", str(state), *flags],
        env={**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
             "TMPDIR": str(root)},
        stderr=subprocess.PIPE, text=True,
    )
    try:
        address = child.stderr.readline().split()[2].removeprefix("http://")
        yield address, nonce
    finally:
        child.terminate()
        child.wait(timeout=5)
        child.stderr.close()


def smoke(binary):
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        state = root / "app-state"
        sentinel = str(root / "not-a-real-acp-command")
        local = {
            "label": "Fixture local",
            "instanceIdOverride": "custom_local",
            "selection": {"source": "local", "commandPath": sentinel,
                          "commandArgs": ["example with spaces", "--literal"]},
        }
        registry = {"selection": {"source": "registry", "agentId": "example-acp"}}
        for enabled, populate in [(False, False), (True, True), (True, False)]:
            with server(binary, state, enabled, root) as (address, nonce):
                origin = f"http://{address}"

                def request(method, path=PATH, body=None, headers=None):
                    conn = http.client.HTTPConnection(address, timeout=4)
                    try:
                        conn.request(method, path, json.dumps(body) if body is not None else None,
                                     headers or {})
                        response = conn.getresponse()
                        payload = response.read()
                        assert response.getheader("Cache-Control") == "private, no-store"
                        return response.status, response.headers, json.loads(payload) if payload else None
                    finally:
                        conn.close()

                assert request("GET")[0] == (401 if enabled else 404)
                code, headers, login = request(
                    "POST", "/api/auth/browser-session", {"credential": nonce},
                    {"Content-Type": "application/json", "Origin": origin},
                )
                assert code == 200
                assert login["scopes"] == (
                    ["orchestration:read", "native-test:acp-drafts:write"] if enabled else ["orchestration:read"]
                )
                cookie = {"Cookie": headers["set-cookie"].split(";")[0]}
                post = {**cookie, "Content-Type": "application/json", "Origin": origin}
                assert request("POST", body=local, headers={**post, "Host": "other.invalid"})[0] == 403
                if not enabled:
                    assert request("POST", body=local, headers=post)[0] == 404
                    continue
                assert request("GET", headers=cookie)[2] == {"drafts": []}
                if not populate:
                    continue
                assert request("POST", body=local, headers={**post, "Cookie": ""})[0] == 401
                assert request("POST", body=local, headers={**post, "Origin": "https://other.invalid"})[0] == 403
                assert request("POST", body=local, headers=cookie)[0] == 403
                assert request("POST", body={**local, "environment": {}}, headers=post)[0] == 400
                assert request("POST", body={**local, "label": "x" * 1500}, headers=post)[0] == 413
                code, _, body = request("POST", body=local, headers=post)
                assert code == 201 and body == {"instanceId": "custom_local", "enabled": False}
                assert request("POST", body=local, headers=post)[0] == 409
                assert request("POST", body=registry, headers=post)[0] == 201
                values = request("GET", headers=cookie)[2]["drafts"]
                assert values == [
                    {"instanceId": "acpRegistry_custom", "displayName": None, "source": "registry", "enabled": False},
                    {"instanceId": "custom_local", "displayName": "Fixture local", "source": "local", "enabled": False},
                ]
                assert not (state / "native-acp-drafts.sqlite").exists()
            assert not list(root.glob("t3-acp-drafts-*"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    options = parser.parse_args()
    smoke(options.server)
    print("Isolated ACP draft create/list, scope, same-origin and cleanup checks passed.")
