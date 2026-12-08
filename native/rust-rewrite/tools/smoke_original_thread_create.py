"""Verify the pinned original dormant thread.create against its disposable native lane."""

import argparse
from contextlib import closing, contextmanager
from datetime import datetime
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

from websockets.exceptions import ConnectionClosedError

from smoke_local_workspace import DEFAULT_READY, listener
from smoke_native_projects import CATALOG, expect
from smoke_original_thread_archive import typed_error
from smoke_original_thread_rename import (
    SYNTHETIC_SECRET,
    TITLES,
    TICKETS,
    call,
    expect_policy_closed,
    expect_upgrade_denied,
    mint,
    open_socket,
    write,
)

PINNED = "02d727552763da9f5440b9c96271f8152dae2454"
DORMANT = "--enable-project-rpc-dormant-create"
INSTANCE = "dormant-create-scratch"
MODEL = "inert-dormant-model"
TYPE = "thread.create"
PROJECTION = "orchestration.getThreadProjection"
EMPTY_COLLECTIONS = (
    "runs", "attempts", "nodes", "subagents", "providerSessions", "providerThreads",
    "providerTurns", "runtimeRequests", "messages", "plans", "turnItems", "checkpointScopes",
    "checkpoints", "contextHandoffs", "contextTransfers", "visibleTurnItems",
)

# Import the untouched pinned contract, not a smoke-local approximation.
CHECK_CODEC = r"""
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const contracts = join(process.argv[1], 'packages/contracts');
const require = createRequire(join(contracts, 'package.json'));
const Schema = await import(pathToFileURL(require.resolve('effect/Schema')).href);
const {
  OrchestrationV2DispatchCommandError, OrchestrationV2GetThreadProjectionError,
  OrchestrationV2RpcSchemas: schemas,
} = await import(pathToFileURL(join(contracts, 'src/orchestrationV2.ts')).href);
const wire = JSON.parse(readFileSync(0, 'utf8'));
function exact(schema, value) {
  const codec = Schema.toCodecJson(schema);
  const decoded = Schema.decodeUnknownSync(codec, {onExcessProperty:'error'})(value);
  assert.deepEqual(Schema.encodeSync(codec)(decoded), value);
}
exact(schemas.dispatchCommand.input, wire.input);
exact(schemas.dispatchCommand.output, wire.ack);
exact(schemas.getThreadTitles.input, wire.titleRequest);
exact(schemas.getThreadTitles.output, wire.titles);
exact(OrchestrationV2DispatchCommandError, wire.error);
exact(schemas.getThreadProjection.input, wire.projectionRequest);
exact(schemas.getThreadProjection.output, wire.projection);
exact(OrchestrationV2GetThreadProjectionError, wire.projectionError);
"""


def verify(source, facts):
    git = ["git", "-C", str(source)]
    head = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True, timeout=5).strip()
    assert head == PINNED, "Provide a separate checkout of the pinned original commit."
    subprocess.run([*git, "diff", "--quiet", "HEAD", "--", "packages/contracts/src"],
                   check=True, timeout=5)
    subprocess.run(
        ["node", "--input-type=module", "--eval", CHECK_CODEC, str(source)],
        input=json.dumps(facts),
        text=True,
        capture_output=True,
        check=True,
        timeout=15,
    )


@contextmanager
def launch(server, scratch, dormant):
    nonce = secrets.token_hex(32)
    args = [str(server), "--listen", "127.0.0.1:0"]
    if dormant:
        args.append(DORMANT)
    else:
        args.extend(["--native-project-metadata", "--state-dir", str(scratch)])
    environment = {"T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(scratch.parent)}
    with listener(args, environment, DEFAULT_READY, nonce, scratch) as address:
        origin = f"http://{address}"

        def request(method, route, body=None, headers=None):
            actual = {"Origin": origin}
            if body is not None:
                actual["Content-Type"] = "application/json"
            actual.update(headers or {})
            encoded = None if body is None else json.dumps(body)
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, route, body=encoded, headers=actual)
                response = conn.getresponse()
                raw = response.read(262_145)
                assert len(raw) <= 262_144
                assert not any(value.encode() in raw for value in (nonce, str(scratch), SYNTHETIC_SECRET))
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, origin


def sign_in(request, nonce):
    status, payload, headers = request(
        "POST", "/api/auth/browser-session", {"credential": nonce},
    )
    assert status == 200 and payload["authenticated"] is True
    cookie = headers.get("Set-Cookie", "").split(";", 1)[0]
    assert "=" in cookie and cookie.partition("=")[2]
    return {"Cookie": cookie}


def create(project, thread):
    return {
        "type": TYPE,
        "commandId": str(uuid4()),
        "projectId": project,
        "threadId": thread,
        "title": "Generated dormant café",
        "createdBy": "user",
        "creationSource": "web",
        "modelSelection": {"instanceId": INSTANCE, "model": MODEL},
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "branch": None,
        "worktreePath": None,
    }


def denied_method(socket, method, payload):
    try:
        call(socket, method, payload, "method-denied")
        raise AssertionError("A method outside the disposable scope reached dispatch.")
    except ConnectionClosedError as error:
        assert error.rcvd is not None and error.rcvd.code == 1008


def projection_error(reply, expected_id):
    assert reply["_tag"] == "Failure" and len(reply["cause"]) == 1
    cause, = reply["cause"]
    assert cause["_tag"] == "Fail"
    error = cause["error"]
    assert set(error) == {"_tag", "threadId", "message"}
    assert error["_tag"] == "OrchestrationV2GetThreadProjectionError"
    assert error["threadId"] == expected_id
    assert isinstance(error["message"], str) and error["message"] and error["message"].isprintable()
    return error


def authored_empty_projection(value, start):
    # Exact envelope intentionally disallows cursors, replay position,
    # history pagination fields, or a synthetic provider/session placeholder.
    assert set(value) == {"thread", "updatedAt", *EMPTY_COLLECTIONS}
    assert all(value[field] == [] for field in EMPTY_COLLECTIONS)
    thread = value["thread"]
    assert thread["id"] == start["threadId"]
    assert thread["providerInstanceId"] == start["modelSelection"]["instanceId"]
    for key in (
        "projectId", "title", "modelSelection", "runtimeMode", "interactionMode",
        "createdBy", "creationSource", "branch", "worktreePath",
    ):
        assert thread[key] == start[key]
    assert thread["historyOrigin"] == "native"
    assert thread["lineage"] == {
        "parentThreadId": None, "relationshipToParent": None, "rootThreadId": start["threadId"],
    }
    assert all(thread[key] is None for key in (
        "activeProviderThreadId", "forkedFrom", "archivedAt", "deletedAt",
        "settledOverride", "settledAt", "lastVisitedAt",
    ))
    assert "pinnedAt" not in thread and "pinOrderKey" not in thread
    assert value["updatedAt"] == thread["updatedAt"] == thread["createdAt"]
    timestamp = datetime.fromisoformat(thread["createdAt"].replace("Z", "+00:00"))
    assert timestamp.utcoffset() is not None and timestamp.utcoffset().total_seconds() == 0


def smoke(server, scratch):
    thread, absent, foreign_project = (str(uuid4()) for _ in range(3))
    with launch(server, scratch, False) as (request, nonce, origin):
        cookie = sign_in(request, nonce)
        before = expect(request("GET", CATALOG, headers=cookie), 200)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, create(foreign_project, thread))
        with open_socket(mint(request, cookie, origin), origin) as socket:
            denied_method(socket, PROJECTION, {"threadId": thread})
        assert expect(request("GET", CATALOG, headers=cookie), 200) == before

    with launch(server, scratch, True) as (request, nonce, origin):
        expect(request("POST", TICKETS), 401)
        cookie = sign_in(request, nonce)
        before = expect(request("GET", CATALOG, headers=cookie), 200)
        scoped_project, = before["projects"]
        assert before["threads"] == []
        project = scoped_project["id"]
        start = create(project, thread)
        lookup = {"threadIds": [thread, absent]}
        projection_request = {"threadId": thread}
        ticket_url = mint(request, cookie, origin)
        bare_url = ticket_url.split("&wsTicket=", 1)[0]
        expect_upgrade_denied(bare_url, origin, 401, additional_headers=cookie)
        expect_upgrade_denied(ticket_url, None, 403)
        expect_upgrade_denied(ticket_url, "https://outside.invalid", 403)
        with open_socket(ticket_url, origin) as socket:
            assert call(socket, TITLES, lookup, "before") == {"_tag": "Success", "value": {}}
            projection_error(call(socket, PROJECTION, projection_request, "not-created"), thread)
            for label, fields in (
                ("foreign", {"projectId": foreign_project}),
                ("branch", {"branch": "refs/heads/generated-only"}),
                ("worktree", {"worktreePath": SYNTHETIC_SECRET}),
                ("model", {"modelSelection": {**start["modelSelection"], "model": SYNTHETIC_SECRET}}),
                ("options", {"modelSelection": {**start["modelSelection"], "options": {}}}),
                ("message", {"initialMessage": {
                    "messageId": str(uuid4()), "text": SYNTHETIC_SECRET, "attachments": [],
                }}),
            ):
                wrong = {**start, "commandId": str(uuid4()), **fields}
                typed_error(write(socket, wrong, f"denied-{label}"), wrong)
            assert expect(request("GET", CATALOG, headers=cookie), 200) == before

            first = write(socket, start, "create")
            assert first == {"_tag": "Success", "value": {"sequence": before["sequence"] + 1}}
            assert write(socket, start, "replay") == first
            changed = {**start, "title": "Different generated title"}
            error = typed_error(write(socket, changed, "changed-replay"), changed)
            labels = call(socket, TITLES, lookup, "after")
            assert labels == {"_tag": "Success", "value": {thread: start["title"]}}
            projection = call(socket, PROJECTION, projection_request, "created-projection")
            assert projection["_tag"] == "Success"
            authored_empty_projection(projection["value"], start)
            missing = projection_error(
                call(socket, PROJECTION, {"threadId": absent}, "unknown-projection"), absent,
            )
            after = expect(request("GET", CATALOG, headers=cookie), 200)
            assert after["sequence"] == first["value"]["sequence"]
            assert after["projects"] == before["projects"]
            assert after["threads"] == [{
                "id": thread, "projectId": project, "title": start["title"], "archivedSequence": None,
            }]
        expect_upgrade_denied(ticket_url, origin, 401)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, start, "new-ticket-replay") == first
            assert call(socket, TITLES, lookup, "new-ticket-labels") == labels
            assert call(socket, PROJECTION, projection_request, "new-ticket-projection") == projection
        for method in ("orchestration.subscribeThread", "orchestration.subscribeShell"):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                denied_method(socket, method, projection_request)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == after

    return {"input": start, "ack": first["value"], "titleRequest": lookup,
            "titles": labels["value"], "error": error, "projectionRequest": projection_request,
            "projection": projection["value"], "projectionError": missing}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("pinned_source", type=Path, help="Untouched original checkout, with its codec dependencies installed")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-dormant-create-smoke-") as temp:
        scratch = Path(temp).resolve() / "default-catalog"
        scratch.mkdir(mode=0o700)
        facts = smoke(args.server.resolve(strict=True), scratch)
    verify(args.pinned_source.resolve(strict=True), facts)
    print("Pinned original dormant creation, replay, titles, and empty point-in-time projection verified on disposable loopback.")
