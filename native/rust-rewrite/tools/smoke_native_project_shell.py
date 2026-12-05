"""Check the opt-in original project-only shell on generated native metadata."""

import argparse
from contextlib import closing, contextmanager
from datetime import datetime, timedelta, timezone
import http.client
import json
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
from uuid import UUID, uuid4

from smoke_approved_files_chat import run
from smoke_fixture_shell import PROTOCOL, SHELL
from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, command, expect, sign_in
from smoke_native_workspace_link import LINK, OK, WORKSPACE

MAX_BODY = 131_072


@contextmanager
def launch(server, state, *, enabled, confidential):
    nonce = secrets.token_hex(32)
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    args = [str(server), "--listen", "127.0.0.1:0", "--state-dir", str(state),
            "--native-project-metadata"]
    if enabled:
        args.append("--enable-project-rpc-shell-compat")
    with listener(args, env, DEFAULT_READY, nonce, state) as address:
        origin = f"http://{address}"

        def request(method, route, body=None, headers=None):
            actual = {"Origin": origin}
            if body is not None:
                actual["Content-Type"] = "application/json"
            for key, value in (headers or {}).items():
                if value is None:
                    actual.pop(key, None)
                else:
                    actual[key] = value
            payload = json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, route, body=payload, headers=actual)
                response = conn.getresponse()
                raw = response.read(MAX_BODY + 1)
                assert len(raw) <= MAX_BODY
                assert nonce.encode() not in raw
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                data = json.loads(raw) if raw else None
                if route.startswith(SHELL) and response.status != 200:
                    redacted = json.dumps(data, ensure_ascii=False)
                    assert not any(value in redacted for value in confidential)
                if route == CATALOG:
                    assert str(state.parent).encode() not in raw
                return response.status, data, response.headers

        yield request, nonce, origin


def offline_link(server, state, project, workspace):
    args = [server, LINK, project, WORKSPACE, workspace, "--state-dir", state]
    rc, out, err = run(args, {**clean_env(), "TMPDIR": str(state.parent)})
    assert rc == 0 and out.splitlines() == [OK] and not err


def native_dates(state):
    # Only this smoke's generated database, opened read-only, supplies the
    # actual metadata observations that the ordinary native REST omits.
    url = (state / "native-projects.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(url, uri=True)) as db:
        return dict((id_, (created, updated)) for id_, created, updated in db.execute(
            "SELECT id, created_at_ms, updated_at_ms FROM projects",
        ))


def assert_projection(shell, snapshot, linked, dates, private_content):
    assert shell["schemaVersion"] == 2
    assert shell["snapshotSequence"] == snapshot["sequence"]
    assert shell["threads"] == shell["archivedThreads"] == []
    actual = {project["id"]: project for project in shell["projects"]}
    rest = {project["id"]: project for project in snapshot["projects"]}
    assert len(shell["projects"]) == len(linked) and set(actual) == set(rest) == set(linked)
    for project_id, row in actual.items():
        metadata = rest[project_id]
        assert row["title"] == metadata["title"]
        assert row["workspaceRoot"] == str(linked[project_id])
        assert row["scripts"] == [] and row["defaultModelSelection"] is None
        assert row.get("repositoryIdentity") is None
        for key, millis in zip(("createdAt", "updatedAt"), dates[project_id], strict=True):
            instant = datetime.fromisoformat(row[key])
            assert instant.tzinfo == timezone.utc and row[key].endswith("Z")
            assert instant == datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(milliseconds=millis)
        assert not any(field in row for field in ("command", "credentials", "environment", "auth"))
    body = json.dumps(shell, ensure_ascii=False)
    assert all(value not in body for value in private_content)


def assert_unavailable(result):
    data = expect(result, 500)
    assert set(data) == {"_tag", "code", "reason", "traceId"}
    assert data["_tag"] == "EnvironmentInternalError"
    assert data["code"] == "internal_error" and data["reason"] == "orchestration_snapshot_failed"
    assert UUID(data["traceId"]).version == 4


def smoke(server, root, verify_schema):
    state = root / "catalog"
    alpha = root / "generated alpha directory"
    beta = root / "generated β directory"
    unlinked_folder = root / "unlinked sibling workspace"
    for directory in (state, alpha, beta, unlinked_folder):
        directory.mkdir(mode=0o700)
    names = ["first generated project", "second generated project"]
    projects = [str(uuid4()) for _ in names]
    linked = dict(zip(projects, (alpha, beta), strict=True))
    private_files = {
        place / f"generated-sidecar-{i}.txt": f"generated-shell-value-{secrets.token_hex(12)}"
        for i, place in enumerate((alpha, beta, unlinked_folder))
    }
    for item, contents in private_files.items():
        item.write_text(contents, encoding="utf-8")
    private_content = (*[item.name for item in private_files], *private_files.values(),
                       unlinked_folder.name)
    renamed_title = "Generated second project renamed café"
    thread_title = "Generated shell blocker"
    confidential = (str(root), alpha.name, beta.name, *names, renamed_title, thread_title,
                    *private_content)

    with launch(server, state, enabled=True, confidential=confidential) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert_unavailable(request("GET", SHELL, headers={**cookie, **PROTOCOL}))

    with launch(server, state, enabled=False, confidential=confidential) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        for project, title in zip(projects, names, strict=True):
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title=title,
            ), cookie), 200)
        expect(request("POST", DISPATCH, command(
            "project.update", projectId=projects[1], title=renamed_title,
        ), cookie), 200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        assert catalog["sequence"] == 3 and catalog["threads"] == []

    dates = native_dates(state)
    offline_link(server, state, projects[0], alpha)
    with launch(server, state, enabled=True, confidential=confidential) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert_unavailable(request("GET", SHELL, headers={**cookie, **PROTOCOL}))
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog
    offline_link(server, state, projects[1], beta)

    with launch(server, state, enabled=False, confidential=confidential) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        expect(request("GET", SHELL, headers={**cookie, **PROTOCOL}), 404)

    with launch(server, state, enabled=True, confidential=confidential) as (request, nonce, origin):
        unsigned = expect(request("GET", SHELL, headers=PROTOCOL), 401)
        assert unsigned["_tag"] == "EnvironmentAuthInvalidError"
        cookie = sign_in(request, nonce, True)
        valid = {**cookie, **PROTOCOL}
        for invalid_header in (
            {"Origin": None}, {"Origin": f"{origin}/"}, {"Origin": "http://other.invalid"},
            {"Host": "other.invalid"},
        ):
            expect(request("GET", SHELL, headers={**valid, **invalid_header}), 403)
        expect(request("GET", SHELL, headers=cookie), 426)
        expect(request("GET", SHELL, headers={**cookie, "X-T3-Orchestration-Protocol": "1"}), 426)
        assert expect(request("HEAD", SHELL, headers=valid), 405) is None
        for query in ("?resumeFrom=3", "?omitOlderSettled=1", "?name=generated"):
            expect(request("GET", SHELL + query, headers=valid), 400)
        shell = expect(request("GET", SHELL, headers=valid), 200)
        assert_projection(shell, catalog, linked, dates, private_content)

    with launch(server, state, enabled=True, confidential=confidential) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        auth = {**cookie, **PROTOCOL}
        assert expect(request("GET", SHELL, headers=auth), 200) == shell
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog
        thread = str(uuid4())
        expect(request("POST", DISPATCH, command(
            "thread.create", projectId=projects[0], threadId=thread, title=thread_title,
        ), cookie), 200)
        assert_unavailable(request("GET", SHELL, headers=auth))
        expect(request("POST", DISPATCH, command("thread.archive", threadId=thread), cookie), 200)
        assert_unavailable(request("GET", SHELL, headers=auth))
        assert expect(request("GET", CATALOG, headers=cookie), 200)["sequence"] == 5

    for path, value in private_files.items():
        assert path.read_text(encoding="utf-8") == value
    if verify_schema:
        subprocess.run(
            ["node", str(Path(__file__).with_name("verify-native-project-shell-schema.mjs"))],
            input=json.dumps({"snapshot": shell}),
            text=True, check=True, timeout=15, capture_output=True,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-project-shell-smoke-") as temp:
        smoke(args.server.resolve(), Path(temp).resolve(), args.verify_original_schema)
    print("Original project-only shell verified on linked generated metadata and after restart.")
