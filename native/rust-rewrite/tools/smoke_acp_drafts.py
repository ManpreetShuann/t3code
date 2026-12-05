"""Check isolated ACP draft create/list/remove with no provider configured or launched."""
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
REMOVE_PATH = f"{PATH}/remove"


@contextmanager
def server(binary, state, enabled, root, web_startup=False):
    flags = ["--test-thread-fixture"]
    if enabled:
        flags.append("--test-acp-drafts")
    if web_startup:
        flags.append("--test-web-startup")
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
        remove_local = {"instanceId": "custom_local"}
        for enabled, populate, web_startup in [
            (False, False, False), (False, False, True), (True, True, False), (True, False, False),
        ]:
            with server(binary, state, enabled, root, web_startup) as (address, nonce):
                origin = f"http://{address}"

                def request(method, path=PATH, body=None, headers=None):
                    conn = http.client.HTTPConnection(address, timeout=4)
                    try:
                        payload = body if isinstance(body, bytes) else (
                            json.dumps(body) if body is not None else None
                        )
                        conn.request(method, path, payload, headers or {})
                        response = conn.getresponse()
                        payload = response.read()
                        assert response.getheader("Cache-Control") == "private, no-store"
                        return response.status, response.headers, json.loads(payload) if payload else None
                    finally:
                        conn.close()

                assert request("GET")[0] == (401 if enabled else 404)
                assert request("POST", REMOVE_PATH, remove_local, {
                    "Content-Type": "application/json", "Origin": origin,
                })[0] == (401 if enabled else 404)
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
                    code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                    assert (code, empty) == (404, None)
                    continue
                assert request("GET", headers=cookie)[2] == {"drafts": []}
                if not populate:
                    code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                    assert (code, empty) == (404, None)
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
                # Scope or input failures do not delete either record.
                for reject_headers, status in [
                    ({**post, "Cookie": ""}, 401),
                    ({**post, "Cookie": "unknown=invalid"}, 401),
                    ({**post, "Host": "other.invalid"}, 403),
                    ({**post, "Origin": "https://other.invalid"}, 403),
                    ({**post, "Origin": origin + "/"}, 403),
                    ({**cookie, "Content-Type": "application/json"}, 403),
                ]:
                    assert request("POST", REMOVE_PATH, remove_local, reject_headers)[0] == status
                for malformed in (
                    {}, {"instanceId": 1}, {"instanceId": "../custom_local"},
                    {**remove_local, "enabled": False},
                    b'null', b'{"instanceId":', b'{"instanceId":"custom_local","instanceId":"other"}',
                ):
                    code, _, error = request("POST", REMOVE_PATH, malformed, post)
                    assert (code, error) == (400, {"code": "invalid_draft"})
                code, _, error = request("POST", REMOVE_PATH, {"instanceId": "x" * 1500}, post)
                assert (code, error) == (413, {"code": "invalid_draft"})
                assert request("GET", headers=cookie)[2] == {"drafts": values}

                code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                assert (code, empty) == (204, None)
                code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                assert (code, empty) == (404, None)
                assert request("GET", headers=cookie)[2] == {"drafts": values[:1]}
                # Recreating the removed ID proves it was released, without activating it.
                code, _, body = request("POST", body=local, headers=post)
                assert (code, body) == (201, {"instanceId": "custom_local", "enabled": False})
                assert request("GET", headers=cookie)[2] == {"drafts": values}
                assert not (state / "native-acp-drafts.sqlite").exists()
            assert not list(root.glob("t3-acp-drafts-*"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    options = parser.parse_args()
    smoke(options.server)
    print("Isolated ACP draft create/list/remove, scope, same-origin and cleanup checks passed.")
