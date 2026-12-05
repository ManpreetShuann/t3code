"""Check isolated ACP draft create/list/rename/remove with no provider configured or launched."""
import argparse
from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
from uuid import UUID

PATH = "/api/native-test/acp-drafts"
REMOVE_PATH = f"{PATH}/remove"
RENAME_PATH = f"{PATH}/rename"
UNKNOWN_REVISION = "8bda60c2-93c9-44b7-a1c1-c5a56e15c52c"


def checked_revision(record):
    value = record["revision"]
    parsed = UUID(value)
    assert str(parsed) == value and parsed.version == 4
    return value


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


def assert_stored_accent(root, instance_id, expected):
    # Inspect only the generated fixture store, while its owning server is
    # alive. The public read endpoint must not expose the saved preview.
    stores = list(root.glob("t3-acp-drafts-*/native-acp-drafts.sqlite"))
    assert len(stores) == 1
    with closing(sqlite3.connect(stores[0].as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA application_id").fetchone() == (0x54334144,)
        row = db.execute(
            "SELECT preview FROM acp_drafts WHERE instance_id = ?", (instance_id,),
        ).fetchone()
    assert row is not None, "Could not find the generated draft."
    instance = json.loads(row[0])["instance"]
    assert instance["enabled"] is False
    if expected is None:
        assert "accentColor" not in instance, "Invalid accent stored as a configuration value."
    else:
        assert instance.get("accentColor") == expected, "Draft did not retain its validated accent."


def smoke(binary):
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        state = root / "app-state"
        sentinel = str(root / "not-a-real-acp-command")
        local = {
            "label": "Fixture local",
            "accentColor": " #aF990B ",
            "instanceIdOverride": "custom_local",
            "selection": {"source": "local", "commandPath": sentinel,
                          "commandArgs": ["example with spaces", "--literal"]},
        }
        registry = {
            "accentColor": "\t#5588Cc ",
            "selection": {"source": "registry", "agentId": "example-acp"},
        }
        remove_local = {"instanceId": "custom_local"}
        rename_unknown = {
            **remove_local,
            "expectedRevision": UNKNOWN_REVISION,
            "displayName": "Renamed fixture",
        }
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
                assert request("POST", RENAME_PATH, rename_unknown, {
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
                    assert request("POST", RENAME_PATH, rename_unknown, post)[0] == 404
                    continue
                assert request("GET", headers=cookie)[2] == {"drafts": []}
                if not populate:
                    code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                    assert (code, empty) == (404, None)
                    assert request("POST", RENAME_PATH, rename_unknown, post)[0] == 404
                    continue
                assert request("POST", body=local, headers={**post, "Cookie": ""})[0] == 401
                assert request("POST", body=local, headers={**post, "Origin": "https://other.invalid"})[0] == 403
                assert request("POST", body=local, headers=cookie)[0] == 403
                assert request("POST", body={**local, "environment": {}}, headers=post)[0] == 400
                assert request("POST", body={**local, "label": "x" * 1500}, headers=post)[0] == 413
                invalid_color_id = "invalid_color"
                assert request("POST", body={
                    **local, "instanceIdOverride": invalid_color_id, "accentColor": "#xyz",
                }, headers=post)[0] == 201
                assert_stored_accent(root, invalid_color_id, None)
                assert request("POST", REMOVE_PATH, {"instanceId": invalid_color_id}, post)[0] == 204
                code, _, body = request("POST", body=local, headers=post)
                assert code == 201 and body == {"instanceId": "custom_local", "enabled": False}
                assert request("POST", body=local, headers=post)[0] == 409
                assert request("POST", body=registry, headers=post)[0] == 201
                assert_stored_accent(root, "custom_local", "#aF990B")
                assert_stored_accent(root, "acpRegistry_custom", "#5588Cc")
                values = request("GET", headers=cookie)[2]["drafts"]
                registry_row, initial_local_row = values
                first_revision = checked_revision(initial_local_row)
                assert checked_revision(registry_row) != first_revision
                assert registry_row == {
                    "instanceId": "acpRegistry_custom", "displayName": None, "source": "registry",
                    "enabled": False, "revision": registry_row["revision"],
                }
                assert initial_local_row == {
                    "instanceId": "custom_local", "displayName": "Fixture local", "source": "local",
                    "enabled": False, "revision": first_revision,
                }
                rename_local = {**rename_unknown, "expectedRevision": first_revision}
                # Scope or input failures do not rename or delete either record.
                for reject_headers, status in [
                    ({**post, "Cookie": ""}, 401),
                    ({**post, "Cookie": "unknown=invalid"}, 401),
                    ({**post, "Host": "other.invalid"}, 403),
                    ({**post, "Origin": "https://other.invalid"}, 403),
                    ({**post, "Origin": origin + "/"}, 403),
                    ({**cookie, "Content-Type": "application/json"}, 403),
                ]:
                    assert request("POST", REMOVE_PATH, remove_local, reject_headers)[0] == status
                    assert request("POST", RENAME_PATH, rename_local, reject_headers)[0] == status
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

                rename_missing_name = {k: v for k, v in rename_local.items() if k != "displayName"}
                for malformed in (
                    {}, rename_missing_name, {**rename_local, "instanceId": "../custom_local"},
                    {**rename_local, "expectedRevision": None},
                    {**rename_local, "expectedRevision": first_revision.upper()},
                    {**rename_local, "displayName": True},
                    {**rename_local, "displayName": " x"},
                    {**rename_local, "displayName": "x" * 257},
                    {**rename_local, "displayName": "x\ny"},
                    {**rename_local, "enabled": True},
                    b'null',
                    ('{"instanceId":"custom_local","expectedRevision":"'
                     + first_revision + '","displayName":"one","displayName":null}').encode(),
                ):
                    code, _, error = request("POST", RENAME_PATH, malformed, post)
                    assert (code, error) == (400, {"code": "invalid_draft"})
                code, _, error = request("POST", RENAME_PATH, {**rename_local, "displayName": "x" * 1500}, post)
                assert (code, error) == (413, {"code": "invalid_draft"})
                assert request("POST", RENAME_PATH, rename_unknown, post)[0] == 409
                assert request("GET", headers=cookie)[2] == {"drafts": values}

                code, _, empty = request("POST", RENAME_PATH, rename_local, post)
                assert (code, empty) == (204, None)
                peer, renamed = request("GET", headers=cookie)[2]["drafts"]
                renamed_revision = checked_revision(renamed)
                assert peer == registry_row and renamed_revision != first_revision
                assert renamed == {
                    **initial_local_row, "displayName": "Renamed fixture", "revision": renamed_revision,
                }
                assert request("POST", RENAME_PATH, rename_local, post)[0] == 409
                assert request("GET", headers=cookie)[2] == {"drafts": [peer, renamed]}
                assert_stored_accent(root, "custom_local", "#aF990B")
                assert_stored_accent(root, "acpRegistry_custom", "#5588Cc")
                clear_name = {**rename_local, "expectedRevision": renamed_revision, "displayName": None}
                code, _, empty = request("POST", RENAME_PATH, clear_name, post)
                assert (code, empty) == (204, None)
                peer, cleared = request("GET", headers=cookie)[2]["drafts"]
                cleared_revision = checked_revision(cleared)
                assert peer == registry_row and cleared_revision not in {first_revision, renamed_revision}
                assert cleared == {**initial_local_row, "displayName": None, "revision": cleared_revision}
                assert_stored_accent(root, "custom_local", "#aF990B")

                code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                assert (code, empty) == (204, None)
                code, _, empty = request("POST", REMOVE_PATH, remove_local, post)
                assert (code, empty) == (404, None)
                assert request("GET", headers=cookie)[2] == {"drafts": [registry_row]}
                stale_after_delete = {**rename_local, "expectedRevision": cleared_revision}
                assert request("POST", RENAME_PATH, stale_after_delete, post)[0] == 404
                # A stale revision must also fail after recreating the very same ID.
                code, _, body = request("POST", body=local, headers=post)
                assert (code, body) == (201, {"instanceId": "custom_local", "enabled": False})
                assert request("POST", RENAME_PATH, stale_after_delete, post)[0] == 409
                peer, recreated = request("GET", headers=cookie)[2]["drafts"]
                recreated_revision = checked_revision(recreated)
                assert peer == registry_row
                assert recreated_revision not in {first_revision, renamed_revision, cleared_revision}
                assert recreated == {**initial_local_row, "revision": recreated_revision}
                assert not (state / "native-acp-drafts.sqlite").exists()
            assert not list(root.glob("t3-acp-drafts-*"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    options = parser.parse_args()
    smoke(options.server)
    print("Isolated ACP draft create/list/rename/remove, revision, accent storage, scope, same-origin and cleanup checks passed.")
