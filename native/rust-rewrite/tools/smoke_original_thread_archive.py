"""Verify original archive/restore commands against disposable native metadata."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import run
from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, command, expect, sign_in
from smoke_original_thread_rename import (
    SYNTHETIC_SECRET, TAG, TICKETS, TITLE, expect_policy_closed, expect_upgrade_denied, mint,
    open_socket, read_reply, write,
)

ARCHIVE = "thread.archive"
RESTORE = "thread.unarchive"
ARCHIVE_FLAG = "--enable-project-rpc-archive-compat"
TITLE_FLAG = "--enable-project-rpc-title-compat"


@contextmanager
def launch(server, state, *flags):
    nonce = secrets.token_hex(32)
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    args = [str(server), "--listen", "127.0.0.1:0", "--native-project-metadata",
            "--state-dir", str(state), *flags]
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
            encoded = json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, route, body=encoded, headers=actual)
                response = conn.getresponse()
                raw = response.read(262_145)
                assert len(raw) <= 262_144
                assert not any(value.encode() in raw for value in (nonce, str(state), SYNTHETIC_SECRET))
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, origin


def typed_error(result, payload):
    assert result["_tag"] == "Failure" and len(result["cause"]) == 1
    cause, = result["cause"]
    assert cause["_tag"] == "Fail"
    error = cause["error"]
    assert set(error) == {"_tag", "commandId", "commandType", "message"}
    assert error["_tag"] == "OrchestrationV2DispatchCommandError"
    assert error["commandId"] == payload["commandId"] and error["commandType"] == payload["type"]
    assert isinstance(error["message"], str) and error["message"] and error["message"].isprintable()
    return error


def receipt(sequence):
    return {"_tag": "Success", "value": {"sequence": sequence}}


def catalog(request, cookie, sequence, archives):
    value = expect(request("GET", CATALOG, headers=cookie), 200)
    assert value["sequence"] == sequence
    assert {row["id"]: row["archivedSequence"] for row in value["threads"]} == archives
    return value


def stored_thread(state, thread_id):
    """Read only this smoke's generated database to check omitted observation times."""
    db_path = (state / "native-projects.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(db_path, uri=True)) as db:
        row = db.execute("""
            SELECT archived_sequence, chat_generation, created_at_ms, updated_at_ms, archived_at_ms
            FROM threads WHERE id = ?
        """, (thread_id,)).fetchone()
    assert row is not None
    return row


def smoke(server, state, verify_original_schema):
    project, first, neighbor = (str(uuid4()) for _ in range(3))
    active = {first: None, neighbor: None}
    archived = {first: 4, neighbor: None}
    archive = command(ARCHIVE, threadId=first)
    restore = command(RESTORE, threadId=first)

    with launch(server, state) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated archive project",
        ), cookie), 200)
        for thread in (first, neighbor):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title="Generated archive thread",
            ), cookie), 200)
        initial = catalog(request, cookie, 3, active)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, archive)
        assert catalog(request, cookie, 3, active) == initial

    initial_first = stored_thread(state, first)
    initial_neighbor = stored_thread(state, neighbor)
    assert initial_first[:2] == (None, 0) and initial_first[4] is None

    with launch(server, state, TITLE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, archive)
        assert catalog(request, cookie, 3, active) == initial

    env = {**clean_env(), "TMPDIR": str(state.parent)}
    rc, out, err = run([
        server, "--native-project-metadata", "--state-dir", state, ARCHIVE_FLAG,
        "--enable-synthetic-project-chat",
    ], env)
    assert rc != 0 and not out and "Listening on" not in err
    assert str(state) not in err

    with launch(server, state, ARCHIVE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        expect(request("POST", TICKETS), 401)
        for wrong in (
            {"Origin": None}, {"Origin": "http://outside.invalid"}, {"Origin": f"{origin}/"},
            {"Host": "outside.invalid"},
        ):
            expect(request("POST", TICKETS, headers={**cookie, **wrong}), 403)
        url = mint(request, cookie, origin)
        expect_upgrade_denied(url, None, 403)
        expect_upgrade_denied(url, "http://outside.invalid", 403)
        expect_upgrade_denied(url.split("&wsTicket=", 1)[0], origin, 401,
                              additional_headers=cookie)
        with open_socket(url, origin) as socket:
            restore_error = typed_error(write(socket, restore, "cannot-restore-active"), restore)
            for i, extra in enumerate((
                {"stopActiveRun": False},
                {"stopMode": SYNTHETIC_SECRET},
                {"title": SYNTHETIC_SECRET},
                {"worktreePath": SYNTHETIC_SECRET},
                {"threadId": "not-a-native-thread"},
            )):
                invalid = {**archive, "commandId": str(uuid4()), **extra}
                typed_error(write(socket, invalid, f"invalid-{i}"), invalid)
            duplicate = {**archive, "commandId": str(uuid4())}
            envelope = json.dumps({"_tag": "Request", "id": "duplicate-thread", "tag": TAG,
                                   "headers": []})
            encoded = json.dumps(duplicate)[:-1] + ',"threadId":' + json.dumps(neighbor)
            socket.send(envelope[:-1] + ',"payload":' + encoded + "}}")
            typed_error(read_reply(socket, "duplicate-thread"), duplicate)
            assert catalog(request, cookie, 3, active) == initial

            assert write(socket, archive, "archive") == receipt(4)
            archived_catalog = catalog(request, cookie, 4, archived)
            archived_row = stored_thread(state, first)
            assert archived_row[:3] == (4, 4, initial_first[2])
            assert isinstance(archived_row[4], int) and archived_row[4] == archived_row[3]
            assert stored_thread(state, neighbor) == initial_neighbor
            assert expect(request("POST", DISPATCH, archive, cookie), 200) == {"sequence": 4}
            changed = {**archive, "threadId": neighbor}
            error = typed_error(write(socket, changed, "changed-replay"), changed)
            expect(request("POST", DISPATCH, changed, cookie), 409)
            redundant = command(ARCHIVE, threadId=first)
            typed_error(write(socket, redundant, "already-archived"), redundant)
            assert catalog(request, cookie, 4, archived) == archived_catalog
            assert stored_thread(state, first) == archived_row
        expect_upgrade_denied(url, origin, 401)
        for denied in (
            command(TITLE, threadId=first, title="Not allowed with archive capability alone"),
            command("thread.delete", threadId=first),
        ):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                expect_policy_closed(socket, denied)

    with launch(server, state, ARCHIVE_FLAG, TITLE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        assert catalog(request, cookie, 4, archived) == archived_catalog
        assert stored_thread(state, first) == archived_row
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, archive, "archive-restart") == receipt(4)
            assert expect(request("POST", DISPATCH, restore, cookie), 200) == {"sequence": 5}
            assert write(socket, restore, "restore-native-replay") == receipt(5)
            assert catalog(request, cookie, 5, active)["threads"] == initial["threads"]
            restored = stored_thread(state, first)
            assert restored[:3] == (None, 5, initial_first[2]) and restored[4] is None

            other_archive = command(ARCHIVE, threadId=neighbor)
            other_restore = command(RESTORE, threadId=neighbor)
            assert expect(request("POST", DISPATCH, other_archive, cookie), 200) == {"sequence": 6}
            assert write(socket, other_archive, "archive-native-replay") == receipt(6)
            assert write(socket, other_restore, "restore-original") == receipt(7)
            assert expect(request("POST", DISPATCH, other_restore, cookie), 200) == {"sequence": 7}
            final = catalog(request, cookie, 7, active)
            restored_neighbor = stored_thread(state, neighbor)
            assert restored_neighbor[:3] == (None, 7, initial_neighbor[2])
            assert restored_neighbor[4] is None

    with launch(server, state, ARCHIVE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, archive, "archive-older-restart") == receipt(4)
            assert write(socket, restore, "restore-restart") == receipt(5)
            assert write(socket, other_archive, "other-archive-restart") == receipt(6)
            assert write(socket, other_restore, "other-restore-restart") == receipt(7)
        assert catalog(request, cookie, 7, active) == final
        assert stored_thread(state, first) == restored
        assert stored_thread(state, neighbor) == restored_neighbor

    if verify_original_schema:
        checker = Path(__file__).with_name("verify-turn-schema.mjs")
        for payload, sequence, typed in ((archive, 4, error), (other_restore, 7, restore_error)):
            # The failure envelope is checked separately for the same command
            # variant; a failure is allowed to use a distinct command ID.
            subprocess.run(
                ["node", str(checker)], text=True, capture_output=True, check=True, timeout=15,
                input=json.dumps({"input": payload, "output": {"sequence": sequence},
                                  "error": typed, "events": []}),
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-archive-rpc-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.verify_original_schema)
    print("Original archive and restore verified over one-use tickets and the native catalog.")
