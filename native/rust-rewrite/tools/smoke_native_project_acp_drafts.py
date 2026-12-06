"""Test durable, disabled local ACP drafts without running a provider."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import shlex
import sqlite3
import tempfile
from uuid import uuid4

from smoke_acp_drafts import checked_revision
from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_project_chat import expect, login

DRAFTS = "/api/native-projects/acp-drafts"
RENAME = f"{DRAFTS}/rename"
COMMAND = f"{DRAFTS}/command"
REMOVE = f"{DRAFTS}/remove"
AUTH = "/api/auth/browser-session"
SCOPE = "native-projects:acp-drafts"
STORE = "native-project-acp-drafts.sqlite"
DESKTOP_OK = "Saved, renamed, replaced the command and removed a disabled local ACP draft."


@contextmanager
def launch(server, state, *, enabled=False, chat=False, confined=()):
    nonce = secrets.token_hex(32)
    flags = ["--native-project-metadata"]
    if enabled:
        flags.append("--enable-project-acp-drafts")
    if chat:
        flags.append("--enable-synthetic-project-chat")
    cmd = [str(server), "--listen", "127.0.0.1:0", "--state-dir", str(state), *flags]
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    with listener(cmd, env, DEFAULT_READY, nonce, state) as address:
        def request(method, route, body=None, headers=None):
            actual = {"Origin": f"http://{address}"}
            if body is not None:
                actual["Content-Type"] = "application/json"
            for key, value in (headers or {}).items():
                if value is None:
                    actual.pop(key, None)
                else:
                    actual[key] = value
            data = body if isinstance(body, bytes) else json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=8)) as connection:
                connection.request(method, route, body=data, headers=actual)
                response = connection.getresponse()
                raw = response.read(65_537)
                assert len(raw) <= 65_536
                assert all(value.encode() not in raw for value in (nonce, str(state), *confined))
                if route.startswith(DRAFTS) or route == AUTH:
                    assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, address


def sign_in(request, nonce, *, enabled, chat=False):
    def scoped_request(*args, **kwargs):
        result = request(*args, **kwargs)
        if args[1] == AUTH:
            scopes = expect(result, 200)["scopes"]
            assert (SCOPE in scopes) == enabled
            assert "native-test:acp-drafts:write" not in scopes
        return result
    return login(scoped_request, nonce, chat)


def check_stored_preview(state, instance_id, accent):
    """Read only the generated test store, never a real T3 database."""
    file = state / STORE
    mode = file.stat().st_mode & 0o777
    assert mode == 0o600, "Generated ACP draft database is not private."
    with closing(sqlite3.connect(file.as_uri() + "?mode=ro", uri=True)) as db:
        row = db.execute("SELECT preview FROM acp_drafts WHERE instance_id=?", (instance_id,)).fetchone()
    assert row, "Generated ACP draft preview was not saved."
    instance = json.loads(row[0])["instance"]
    assert instance["enabled"] is False
    assert instance.get("accentColor") == accent


def draft_edit(instance_id, revision, **fields):
    return {"instanceId": instance_id, "expectedRevision": revision, **fields}


def smoke(server, root):
    state = root / "durable-catalog"
    state.mkdir(mode=0o700)
    never_run = root / "nonexistent-generated-agent"
    only_argument = "generated-argument-" + secrets.token_hex(12)
    confined = (str(root), never_run.name, only_argument)
    draft_id = "generated_local"
    draft = {
        "selection": {
            "source": "local", "commandPath": str(never_run),
            "commandArgs": [only_argument, "literal test argument"],
        },
        "label": "Generated draft",
        "accentColor": "#1aB2cD",
        "instanceIdOverride": draft_id,
    }
    replacement_path = root / "nonexistent-replacement-agent"
    literal = "  generated literal café ; $VALUE  "
    replacement = {"commandPath": str(replacement_path), "commandArgs": ["", literal, literal]}
    confined = (*confined, draft["selection"]["commandArgs"][1],
                replacement_path.name, "generated literal", "$VALUE")

    with launch(server, state, chat=True, confined=confined) as (request, nonce, _):
        headers = sign_in(request, nonce, enabled=False, chat=True)
        for method, route, body in (
            ("GET", DRAFTS, None), ("POST", DRAFTS, draft),
            ("POST", RENAME, draft_edit(draft_id, str(uuid4()), displayName="New")),
            ("POST", REMOVE, draft_edit(draft_id, str(uuid4()))),
            ("POST", COMMAND, draft_edit(draft_id, str(uuid4()), **replacement)),
        ):
            expect(request(method, route, body, headers), 404)
        assert not (state / STORE).exists(), "Opt-out mode created a draft storage file."

    with launch(server, state, enabled=True, confined=confined) as (request, nonce, _):
        remove = draft_edit(draft_id, str(uuid4()))
        rename = {**remove, "displayName": "Generated renamed draft"}
        request_cases = [
            ("GET", DRAFTS, None), ("POST", DRAFTS, draft),
            ("POST", RENAME, rename), ("POST", REMOVE, remove),
            ("POST", COMMAND, {**remove, **replacement}),
        ]
        for method, route, payload in request_cases:
            expect(request(method, route, payload), 401)
        cookie = sign_in(request, nonce, enabled=True)
        for method, route, payload in request_cases:
            for wrong in (
                {"Origin": None}, {"Origin": "https://other.invalid"}, {"Host": "other.invalid"},
            ):
                expect(request(method, route, payload, {**cookie, **wrong}), 403)
            expect(request(method, f"{route}?mode=unexpected", payload, cookie), 400)
        expect(request("GET", "/api/native-test/acp-drafts", headers=cookie), 404)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": []}

        for invalid in (
            {**draft, "selection": {"source": "registry", "agentId": "generated-example"}},
            {**draft, "enabled": True},
            {**draft, "selection": {**draft["selection"], "environment": {"UNSUPPORTED": "test"}}},
            {**draft, "selection": {**draft["selection"], "credentials": "unsupported"}},
            {**draft, "selection": {"source": "local", "commandPath": " "}},
            b'null',
            b'{"selection":{"source":"local","source":"registry"}}',
        ):
            expect(request("POST", DRAFTS, invalid, cookie), 400)
        expect(request("POST", DRAFTS, {**draft, "label": "x" * 8300}, cookie), 413)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": []}

        assert expect(request("POST", DRAFTS, draft, cookie), 201) == {
            "instanceId": draft_id, "enabled": False,
        }
        expect(request("POST", DRAFTS, draft, cookie), 409)
        first, = expect(request("GET", DRAFTS, headers=cookie), 200)["drafts"]
        first_revision = checked_revision(first)
        assert first == {
            "instanceId": draft_id, "enabled": False, "source": "local",
            "displayName": "Generated draft", "revision": first_revision,
        }
        check_stored_preview(state, draft_id, "#1aB2cD")
        for malformed in (
            {"instanceId": draft_id},
            draft_edit(draft_id, first_revision.upper()),
            draft_edit(draft_id, first_revision, enabled=True),
            b'null',
        ):
            expect(request("POST", REMOVE, malformed, cookie), 400)
        expect(request("POST", RENAME, rename, cookie), 409)
        expect(request("POST", REMOVE, remove, cookie), 409)
        assert expect(request("POST", RENAME, {
            **rename, "expectedRevision": first_revision,
        }, cookie), 204) is None
        renamed, = expect(request("GET", DRAFTS, headers=cookie), 200)["drafts"]
        second_revision = checked_revision(renamed)
        assert second_revision != first_revision
        assert renamed == {
            **first, "displayName": rename["displayName"], "revision": second_revision,
        }
        expect(request("POST", REMOVE, draft_edit(draft_id, first_revision), cookie), 409)
        check_stored_preview(state, draft_id, "#1aB2cD")
        edit = draft_edit(draft_id, second_revision, **replacement)
        for malformed in (
            draft_edit(draft_id, second_revision, commandPath=str(replacement_path)),
            {**edit, "commandPath": " "},
            {**edit, "commandArgs": None},
            {**edit, "commandArgs": ["unsafe\nline"]},
            {**edit, "expectedRevision": second_revision.upper()},
            {**edit, "source": "registry"},
            {**edit, "enabled": True},
            {**edit, "displayName": "Must not change"},
            {**edit, "environment": {"UNSUPPORTED": "test"}},
            b'null',
        ):
            expect(request("POST", COMMAND, malformed, cookie), 400)
        expect(request("POST", COMMAND, {**edit, "commandPath": "x" * 8300}, cookie), 413)
        expect(request("POST", COMMAND, {
            **edit, "instanceId": "missing_generated",
        }, cookie), 404)
        expect(request("POST", COMMAND, {
            **edit, "expectedRevision": first_revision,
        }, cookie), 409)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": [renamed]}

        assert expect(request("POST", COMMAND, edit, cookie), 204) is None
        replaced, = expect(request("GET", DRAFTS, headers=cookie), 200)["drafts"]
        replaced_revision = checked_revision(replaced)
        assert replaced_revision not in {first_revision, second_revision}
        assert replaced == {**renamed, "revision": replaced_revision}
        # Stale commands fail even when the submitted values already match.
        expect(request("POST", COMMAND, edit, cookie), 409)
        exact = {**edit, "expectedRevision": replaced_revision}
        assert expect(request("POST", COMMAND, exact, cookie), 204) is None
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": [replaced]}
        check_stored_preview(state, draft_id, "#1aB2cD")
        old_cookie = cookie

    with launch(server, state, confined=confined) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=False)
        expect(request("GET", DRAFTS, headers=cookie), 404)

    with launch(server, state, enabled=True, chat=True, confined=confined) as (request, nonce, _):
        expect(request("GET", DRAFTS, headers=old_cookie), 401)
        cookie = sign_in(request, nonce, enabled=True, chat=True)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": [replaced]}
        check_stored_preview(state, draft_id, "#1aB2cD")
        # A no-op after restart proves the actual replacement was retained.
        expect(request("POST", COMMAND, exact, cookie), 204)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": [replaced]}
        expect(request("POST", RENAME, draft_edit(draft_id, replaced_revision, displayName=None),
                       cookie), 204)
        cleared, = expect(request("GET", DRAFTS, headers=cookie), 200)["drafts"]
        final_revision = checked_revision(cleared)
        assert final_revision not in {first_revision, second_revision, replaced_revision}
        assert cleared == {**replaced, "displayName": None, "revision": final_revision}
        expect(request("POST", REMOVE, draft_edit(draft_id, second_revision), cookie), 409)
        delete = draft_edit(draft_id, final_revision)
        assert expect(request("POST", REMOVE, delete, cookie), 204) is None
        expect(request("POST", REMOVE, delete, cookie), 404)
        expect(request("POST", COMMAND, {**delete, **replacement}, cookie), 404)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": []}
        expect(request("POST", DRAFTS, draft, cookie), 201)
        expect(request("POST", REMOVE, delete, cookie), 409)
        expect(request("POST", COMMAND, {**delete, **replacement}, cookie), 409)

    with launch(server, state, enabled=True, confined=confined) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=True)
        recreated, = expect(request("GET", DRAFTS, headers=cookie), 200)["drafts"]
        revision = checked_revision(recreated)
        assert revision not in {first_revision, second_revision, replaced_revision, final_revision}
        assert recreated == {**first, "revision": revision}
        expect(request("POST", REMOVE, draft_edit(draft_id, revision), cookie), 204)
    assert not never_run.exists() and not replacement_path.exists()


def desktop_smoke(server, desktop, root):
    state = root / "native-catalog"
    state.mkdir(mode=0o700)
    direct = [desktop, "--check-native-projects", "--check-native-project-acp-drafts"]
    for enabled in (False, True):
        with launch(server, state, enabled=enabled) as (_, nonce, address):
            env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
            rc, out, err = run([*direct, "--server", address], env)
            assert nonce not in out + err and str(root) not in out + err
            if enabled:
                assert rc == 0 and out.splitlines() == [DESKTOP_OK] and not err
            else:
                assert rc != 0 and DESKTOP_OK not in out, "Native draft probe accepted opt-out mode."

    # The diagnostic is deliberately destructive only within its own new
    # draft. It must refuse a populated generated store before doing any work.
    seeded = {
        "selection": {"source": "local", "commandPath": "/generated-preview/never-run-seed"},
        "label": "Keep this disabled draft",
        "instanceIdOverride": "preserve_generated",
    }
    with launch(server, state, enabled=True) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=True)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == {"drafts": []}
        expect(request("POST", DRAFTS, seeded, cookie), 201)
        before = expect(request("GET", DRAFTS, headers=cookie), 200)
    with launch(server, state, enabled=True) as (_, nonce, address):
        env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
        rc, out, err = run([*direct, "--server", address], env)
        assert rc != 0 and not out and "empty disposable catalog" in err
        assert nonce not in err and str(root) not in err and "preserve_generated" not in err
    with launch(server, state, enabled=True) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=True)
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == before

    # Verify the actual launcher's opt-in while both modes remain compatible.
    launcher = Path(__file__).resolve().with_name("run_native_projects.sh")
    scratch = root / "launcher-scratch"
    scratch.mkdir(mode=0o700)
    env = {
        **clean_env(), "CARGO_TARGET_DIR": str(server.parent.parent),
        "T3_DESKTOP_TARGET_DIR": str(desktop.parent.parent), "TMPDIR": str(scratch),
    }
    base = ["bash", launcher, "--headless", "--no-build"]
    for feature_flags in (["--acp-drafts", "--synthetic-chat"],
                          ["--synthetic-chat", "--acp-drafts"]):
        rc, out, err = run([*base, *feature_flags], env)
        assert rc == 0 and not err
        assert out.splitlines() == ["Native synthetic project streaming and Stop verified."]
        assert str(root) not in out and not SECRET_SHAPE.search(out)
        assert not list(scratch.iterdir())

    # The ordinary headless launcher is intentionally read-only. For the
    # smoke only, append the real desktop's explicit opt-in diagnostic to
    # prove the launcher grants the server scope only when requested.
    wrapper = root / "wrapper-target" / "debug" / desktop.name
    wrapper.parent.mkdir(mode=0o700, parents=True)
    wrapper.write_text(
        '#!/bin/sh\nexec ' + shlex.quote(str(desktop))
        + ' "$@" --check-native-project-acp-drafts\n', encoding="utf-8",
    )
    wrapper.chmod(0o700)
    wrapper_env = {**env, "T3_DESKTOP_TARGET_DIR": str(wrapper.parent.parent)}
    for flags, enabled in (([], False), (["--acp-drafts"], True)):
        rc, out, err = run([*base, *flags], wrapper_env)
        assert str(root) not in out + err and not SECRET_SHAPE.search(out + err)
        if enabled:
            assert rc == 0 and out.splitlines() == [DESKTOP_OK] and not err
        else:
            assert rc != 0 and DESKTOP_OK not in out
        assert not list(scratch.iterdir())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    server = args.server.resolve()
    with tempfile.TemporaryDirectory(prefix="t3-native-project-acp-drafts-smoke-") as temp:
        root = Path(temp).resolve()
        smoke(server, root)
        if args.desktop:
            desktop_smoke(server, args.desktop.resolve(), root)
    print("Native project local ACP drafts verified disabled, scoped, and durable without providers.")
