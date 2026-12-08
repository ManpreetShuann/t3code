"""Check the opt-in event-backed original shell over authenticated loopback."""

import argparse
import base64
from contextlib import closing, contextmanager
from datetime import datetime
import hashlib
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

from smoke_local_workspace import DEFAULT_READY, listener
from smoke_native_projects import expect
from smoke_original_thread_archive import typed_error
from smoke_original_thread_create import (
    CHECK_CODEC, EMPTY_COLLECTIONS, PINNED, PROJECTION, create, denied_method,
    projection_error, sign_in,
)
from smoke_original_thread_rename import (
    SYNTHETIC_SECRET, TICKETS, expect_policy_closed, expect_upgrade_denied,
    call, mint, open_socket, write,
)

SHELL = "/api/orchestration/shell"
MODE = "--enable-project-rpc-event-shell"
PROTOCOL = {"x-t3-orchestration-protocol": "2"}
CODEC = CHECK_CODEC.split("exact(schemas.dispatchCommand.input", 1)[0].replace(
    "OrchestrationV2RpcSchemas: schemas,",
    "OrchestrationV2RpcSchemas: schemas, OrchestrationV2ShellHttpSnapshot,",
) + """
exact(OrchestrationV2ShellHttpSnapshot, wire.before);
exact(OrchestrationV2ShellHttpSnapshot, wire.after);
exact(schemas.dispatchCommand.input, wire.input);
exact(schemas.dispatchCommand.output, wire.ack);
exact(OrchestrationV2DispatchCommandError, wire.error);
exact(schemas.getThreadProjection.input, wire.projectionRequest);
exact(schemas.getThreadProjection.input, wire.foreignProjectionRequest);
exact(schemas.getThreadProjection.output, wire.projection);
exact(OrchestrationV2GetThreadProjectionError, wire.projectionError);
"""


@contextmanager
def launch(server, scratch, enabled):
    nonce = secrets.token_hex(32)
    args = [str(server), "--listen", "127.0.0.1:0"]
    if enabled:
        args.append(MODE)
    else:
        args.extend(["--state-dir", str(scratch / "default-state")])
    env = {"T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(scratch)}
    with listener(args, env, DEFAULT_READY, nonce, scratch) as address:
        origin = f"http://{address}"

        def request(method, route, body=None, headers=None):
            outgoing = {"Origin": origin}
            if body is not None:
                outgoing["Content-Type"] = "application/json"
            outgoing.update(headers or {})
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, route, json.dumps(body) if body is not None else None, outgoing)
                response = conn.getresponse()
                raw = response.read(262_145)
                assert len(raw) <= 262_144
                assert all(secret.encode() not in raw for secret in (nonce, SYNTHETIC_SECRET))
                if raw and "application/json" in response.getheader("Content-Type", ""):
                    parsed = json.loads(raw)
                else:
                    parsed = None
                return response.status, parsed, response.headers

        yield request, nonce, origin


def denied(reply):
    assert reply[0] >= 400, f"Unscoped shell request was accepted: {reply[0]}"


def read_shell(request, cookie):
    return expect(request("GET", SHELL, headers={**cookie, **PROTOCOL}), 200)


def rpc_create(request, cookie, origin, command, name):
    with open_socket(mint(request, cookie, origin), origin) as socket:
        return write(socket, command, name)


def exact_empty_projection(value, command, shell_thread):
    assert set(value) == {"thread", "updatedAt", *EMPTY_COLLECTIONS}
    assert all(value[key] == [] for key in EMPTY_COLLECTIONS)
    expected = {
        key: command[key] for key in (
            "projectId", "title", "createdBy", "creationSource", "modelSelection",
            "runtimeMode", "interactionMode", "branch", "worktreePath", "titleRenamed",
        )
    }
    expected.update({
        "id": command["threadId"],
        "providerInstanceId": command["modelSelection"]["instanceId"],
        "activeProviderThreadId": None,
        "pullRequests": [],
        "lineage": {
            "parentThreadId": None, "relationshipToParent": None,
            "rootThreadId": command["threadId"],
        },
        "forkedFrom": None,
        "createdAt": shell_thread["createdAt"],
        "updatedAt": shell_thread["updatedAt"],
        "archivedAt": None,
        "settledOverride": None,
        "settledAt": None,
        "snoozedUntil": None,
        "lastVisitedAt": None,
        "deletedAt": None,
    })
    assert value["thread"] == expected
    assert value["updatedAt"] == expected["updatedAt"] == expected["createdAt"]
    assert datetime.fromisoformat(value["updatedAt"].replace("Z", "+00:00")).utcoffset().total_seconds() == 0


def smoke(server, scratch):
    thread, foreign = (str(uuid4()) for _ in range(2))
    projection_request = {"threadId": thread}
    foreign_projection_request = {"threadId": foreign}
    with launch(server, scratch, False) as (request, nonce, origin):
        cookie = sign_in(request, nonce)
        denied(request("GET", SHELL, headers={**cookie, **PROTOCOL}))
        for method, payload in (
            (PROJECTION, projection_request), ("orchestration.subscribeShell", {}),
        ):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                denied_method(socket, method, payload)

    with launch(server, scratch, True) as (request, nonce, origin):
        denied(request("GET", SHELL, headers=PROTOCOL))
        denied(request("POST", TICKETS))
        cookie = sign_in(request, nonce)
        good = {**cookie, **PROTOCOL}
        denied(request("GET", SHELL, headers=cookie))
        denied(request("GET", SHELL, headers={**good, "Origin": "https://outside.invalid"}))
        denied(request("GET", SHELL + "?resumeFrom=1", headers=good))
        denied(request("GET", "/api/native-projects", headers=cookie))
        before = read_shell(request, cookie)
        project, = before["projects"]
        assert before["schemaVersion"] == 2
        assert before["snapshotSequence"] == 1
        assert before["threads"] == before["archivedThreads"] == []
        assert project["title"] == "Dormant shell scratch project"
        workspace = Path(project["workspaceRoot"])
        assert workspace.is_absolute() and workspace.is_dir()
        assert workspace.name == "workspace" and workspace.parent.parent == scratch
        assert workspace.parent.name.startswith("t3-dormant-shell-")
        assert not (workspace / ".git").exists()
        assert project.get("repositoryIdentity") is None
        identity = json.dumps([project["id"], None], ensure_ascii=False, separators=(",", ":"))
        digest = base64.urlsafe_b64encode(hashlib.sha256(identity.encode()).digest())
        assert before["projectIdentities"] == digest.decode().rstrip("=")

        start = create(project["id"], thread)
        start["modelSelection"]["instanceId"] = "dormant-shell-scratch"
        start.update(creationSource="mobile", interactionMode="plan", titleRenamed=True)
        ticket = mint(request, cookie, origin)
        expect_upgrade_denied(ticket.split("&wsTicket=", 1)[0], origin, 400, additional_headers=cookie)
        expect_upgrade_denied(ticket, "https://outside.invalid", 403)
        wrong = {**start, "projectId": foreign, "commandId": str(uuid4())}
        typed_error(rpc_create(request, cookie, origin, wrong, "wrong-project"), wrong)
        wrong = {**start, "branch": "refs/heads/isolated-rejected", "commandId": str(uuid4())}
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, wrong)
        assert read_shell(request, cookie) == before
        with open_socket(ticket, origin) as socket:
            projection_error(call(socket, PROJECTION, projection_request, "not-created"), thread)
            accepted = write(socket, start, "create")
            projection = call(socket, PROJECTION, projection_request, "created-projection")
            assert projection["_tag"] == "Success"
            missing = projection_error(
                call(socket, PROJECTION, foreign_projection_request, "foreign-projection"),
                foreign,
            )
        expect_upgrade_denied(ticket, origin, 401)
        assert accepted == {"_tag": "Success", "value": {"sequence": before["snapshotSequence"] + 1}}
        after = read_shell(request, cookie)
        row, = after["threads"]
        assert after["snapshotSequence"] == accepted["value"]["sequence"]
        assert after["projects"] == before["projects"] and not after["archivedThreads"]
        assert after["projectIdentities"] == before["projectIdentities"]
        assert row["id"] == thread
        for key in ("title", "projectId", "createdBy", "creationSource", "modelSelection",
                    "branch", "worktreePath", "interactionMode", "runtimeMode"):
            assert row[key] == start[key]
        assert row["lineage"]["rootThreadId"] == thread
        assert all(row[key] is None for key in ("activeProviderThreadId", "latestRunId", "activeRunId"))
        assert rpc_create(request, cookie, origin, start, "same-receipt") == accepted
        changed = {**start, "title": "Conflicting generated title"}
        error = typed_error(rpc_create(request, cookie, origin, changed, "changed-replay"), changed)
        exact_empty_projection(projection["value"], start, row)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert call(socket, PROJECTION, projection_request, "new-ticket-projection") == projection
        for method, payload in (
            ("orchestration.getThreadTitles", {"threadIds": [thread]}),
            (PROJECTION, {**projection_request, "cursor": str(after["snapshotSequence"])}),
        ):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                denied_method(socket, method, payload)
        assert read_shell(request, cookie) == after
        return {
            "before": before, "after": after, "input": start, "ack": accepted["value"],
            "error": error, "projectionRequest": projection_request,
            "foreignProjectionRequest": foreign_projection_request,
            "projection": projection["value"], "projectionError": missing,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("pinned_source", type=Path)
    args = parser.parse_args()
    source = args.pinned_source.resolve(strict=True)
    git = ["git", "-C", str(source)]
    assert subprocess.check_output([*git, "rev-parse", "HEAD"], text=True, timeout=5).strip() == PINNED
    subprocess.run([*git, "diff", "--quiet", "HEAD", "--", "packages/contracts/src"],
                   check=True, timeout=5)
    with tempfile.TemporaryDirectory(prefix="t3-event-shell-smoke-") as scratch:
        witness = smoke(args.server.resolve(strict=True), Path(scratch).resolve())
    subprocess.run(
        ["node", "--input-type=module", "--eval", CODEC, str(source)],
        input=json.dumps(witness), text=True, timeout=15, check=True,
    )
    print("Pinned shell and thread projection read the same committed dormant thread without advancing the event cursor.")


if __name__ == "__main__":
    main()
