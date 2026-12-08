"""Verify the pinned original dormant thread.create against its disposable native lane."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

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
  OrchestrationV2DispatchCommandError, OrchestrationV2RpcSchemas: schemas,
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


def smoke(server, scratch):
    thread, absent, foreign_project = (str(uuid4()) for _ in range(3))
    with launch(server, scratch, False) as (request, nonce, origin):
        cookie = sign_in(request, nonce)
        before = expect(request("GET", CATALOG, headers=cookie), 200)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, create(foreign_project, thread))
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
        ticket_url = mint(request, cookie, origin)
        bare_url = ticket_url.split("&wsTicket=", 1)[0]
        expect_upgrade_denied(bare_url, origin, 401, additional_headers=cookie)
        expect_upgrade_denied(ticket_url, None, 403)
        expect_upgrade_denied(ticket_url, "https://outside.invalid", 403)
        with open_socket(ticket_url, origin) as socket:
            assert call(socket, TITLES, lookup, "before") == {"_tag": "Success", "value": {}}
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
        assert expect(request("GET", CATALOG, headers=cookie), 200) == after

    return {"input": start, "ack": first["value"], "titleRequest": lookup,
            "titles": labels["value"], "error": error}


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
    print("Pinned original dormant thread creation, replay, and title lookup verified on disposable loopback.")
