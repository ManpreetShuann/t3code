"""Check the opt-in event-backed original shell over authenticated loopback."""

import argparse
import base64
from contextlib import closing, contextmanager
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
from smoke_original_thread_create import CHECK_CODEC, PINNED, create, denied_method, sign_in
from smoke_original_thread_rename import (
    SYNTHETIC_SECRET, TICKETS, expect_policy_closed, expect_upgrade_denied,
    mint, open_socket, write,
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


def smoke(server, scratch):
    with launch(server, scratch, False) as (request, nonce, _):
        cookie = sign_in(request, nonce)
        denied(request("GET", SHELL, headers={**cookie, **PROTOCOL}))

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

        thread, foreign = (str(uuid4()) for _ in range(2))
        start = create(project["id"], thread)
        start["modelSelection"]["instanceId"] = "dormant-shell-scratch"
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
            accepted = write(socket, start, "create")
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
        with open_socket(mint(request, cookie, origin), origin) as socket:
            denied_method(socket, "orchestration.getThreadProjection", {"threadId": thread})
        assert read_shell(request, cookie) == after
        return {"before": before, "after": after, "input": start, "ack": accepted["value"], "error": error}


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
    print("Pinned original shell exposed the committed project and thread with the actual event cursor.")


if __name__ == "__main__":
    main()
