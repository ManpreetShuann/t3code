"""Exercise the isolated original dormant-root projection over loopback."""
import argparse
from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from websockets.exceptions import ConnectionClosedError

from smoke_fixture_turn import rpc
from smoke_local_workspace import DEFAULT_READY, listener
from smoke_original_thread_rename import expect_upgrade_denied, mint, open_socket

FLAG = "--test-dormant-projection"
BOOTSTRAP = "T3_NATIVE_DESKTOP_BOOTSTRAP"
TICKETS = "/api/auth/websocket-ticket/rpc"
SESSION = "/api/auth/browser-session"
METHOD = "orchestration.getThreadProjection"
PROJECT = "b3ff42a1-86e2-42ae-9301-9a5dd9647000"
THREAD = "b3ff42a1-86e2-42ae-9301-9a5dd9647001"
UNKNOWN = "b3ff42a1-86e2-42ae-9301-9a5dd9647002"
HISTORY = (
    "runs", "attempts", "nodes", "subagents", "providerSessions", "providerThreads",
    "providerTurns", "runtimeRequests", "messages", "plans", "turnItems", "checkpointScopes",
    "checkpoints", "contextHandoffs", "contextTransfers", "visibleTurnItems",
)


def isolated_env():
    # The generated child needs no inherited settings, tokens, or home.
    return {"PATH": os.defpath, "LANG": "C.UTF-8"}


@contextmanager
def launch(server, state, enabled):
    nonce = secrets.token_hex(32)
    env = {**isolated_env(), BOOTSTRAP: nonce, "TMPDIR": str(state.parent)}
    args = [server, "--listen", "127.0.0.1:0", "--state-dir", state]
    if enabled:
        args.append(FLAG)
    with listener(args, env, DEFAULT_READY, nonce, state) as address:
        origin = f"http://{address}"

        def request(method, path, body=None, headers=None):
            actual = {"Origin": origin, **(headers or {})}
            actual = {key: val for key, val in actual.items() if val is not None}
            if body is not None:
                actual["Content-Type"] = "application/json"
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, path, body=json.dumps(body) if body is not None else None,
                             headers=actual)
                result = conn.getresponse()
                raw = result.read(65537)
                assert len(raw) <= 65536 and str(state).encode() not in raw and nonce.encode() not in raw
                return result.status, json.loads(raw) if raw else None, result.headers

        yield request, origin, address, nonce


def login(request, nonce):
    status, result, headers = request("POST", SESSION, {"credential": nonce})
    assert status == 200
    assert result["permissions"] == result["scopes"] == ["orchestration:read"]
    assert headers.get("Cache-Control") == "private, no-store"
    return {"Cookie": headers["Set-Cookie"].split(";")[0]}


def policy_denied(socket, method, payload):
    try:
        rpc(socket, method, payload, "not-permitted")
    except ConnectionClosedError as error:
        assert error.rcvd is not None and error.rcvd.code == 1008
    else:
        raise AssertionError(f"{method} accepted a request outside this fixture")


def denied_launch(server, state, args, env, address="127.0.0.1:0"):
    result = subprocess.run(
        [server, "--listen", address, "--state-dir", state, FLAG, *args],
        env={**env, "TMPDIR": str(state.parent)}, cwd=state.parent,
        capture_output=True, text=True, timeout=5,
    )
    output = result.stdout + result.stderr
    assert result.returncode != 0 and not DEFAULT_READY.search(output)
    if env.get(BOOTSTRAP):
        assert env[BOOTSTRAP] not in output


def check(server, root, verify_original_schema):
    states = []
    for name in ("baseline", "fixture", "nonempty", "no-bootstrap", "conflicting", "non-loopback"):
        path = root / name
        path.mkdir(mode=0o700)
        states.append(path)
    baseline, fixture, nonempty, no_bootstrap, conflicting, non_loopback = states
    known = {"threadId": THREAD}
    missing = {"threadId": UNKNOWN}

    with launch(server, baseline, False) as (request, origin, _, nonce):
        cookie = login(request, nonce)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            policy_denied(socket, METHOD, known)

    dirty = nonempty / ".sentinel"
    dirty.write_text("generated input must stay unchanged", encoding="utf-8")
    env = isolated_env()
    opts = {**env, BOOTSTRAP: secrets.token_hex(32)}
    denied_launch(server, no_bootstrap, [], env)
    denied_launch(server, no_bootstrap, [], {**env, BOOTSTRAP: "malformed-bootstrap-test"})
    denied_launch(server, nonempty, [], opts)
    denied_launch(server, conflicting, ["--native-project-metadata"], opts)
    denied_launch(server, conflicting, ["--test-thread-fixture"], opts)
    denied_launch(server, non_loopback, [], opts, address="0.0.0.0:0")
    assert set(nonempty.iterdir()) == {dirty}
    assert dirty.read_text(encoding="utf-8") == "generated input must stay unchanged"
    assert not any(no_bootstrap.iterdir())
    assert not any(conflicting.iterdir())
    assert not any(non_loopback.iterdir())

    with launch(server, fixture, True) as (request, origin, address, nonce):
        cookie = login(request, nonce)
        assert request("POST", SESSION, {"credential": nonce})[0] != 200
        assert request("POST", TICKETS)[0] == 401
        assert request("POST", TICKETS, headers={**cookie, "Origin": None})[0] == 403
        assert request("POST", TICKETS, headers={**cookie, "Origin": "http://outside.invalid"})[0] == 403
        assert request("POST", TICKETS, headers={**cookie, "Host": "localhost:" + address.split(":")[1]})[0] == 403

        ticket = mint(request, cookie, origin)
        expect_upgrade_denied(ticket, "http://outside.invalid", 403)
        expect_upgrade_denied(ticket, None, 403)
        expect_upgrade_denied(ticket.split("&wsTicket=", 1)[0], origin, 401, additional_headers=cookie)
        with open_socket(ticket, origin) as socket:
            result = rpc(socket, METHOD, known, "dormant")["exit"]
            assert result["_tag"] == "Success"
            projection = result["value"]
            assert set(projection) == {"thread", "updatedAt", *HISTORY}
            assert all(projection[key] == [] for key in HISTORY)
            thread = projection["thread"]
            assert thread["id"] == THREAD and thread["title"] == "Dormant preview thread"
            assert thread["projectId"] == PROJECT
            assert thread["runtimeMode"] == "approval-required" and thread["interactionMode"] == "default"
            assert thread["createdBy"] == "system" and thread["creationSource"] == "server"
            assert thread["providerInstanceId"] == "fixture-acp"
            assert thread["modelSelection"] == {"instanceId": "fixture-acp", "model": "preview-model"}
            assert thread["lineage"] == {"rootThreadId": THREAD, "parentThreadId": None,
                                         "relationshipToParent": None}
            assert thread["createdAt"] == thread["updatedAt"] == projection["updatedAt"]
            for field in ("branch", "worktreePath", "activeProviderThreadId", "archivedAt",
                          "deletedAt", "forkedFrom"):
                assert thread[field] is None
            failed = rpc(socket, METHOD, missing, "unknown")["exit"]
            assert failed["_tag"] == "Failure" and len(failed["cause"]) == 1
            error = failed["cause"][0]["error"]
            assert error["_tag"] == "OrchestrationV2GetThreadProjectionError"
            assert error["threadId"] == UNKNOWN
            assert nonce not in json.dumps([projection, error]) and str(fixture) not in json.dumps([projection, error])
        expect_upgrade_denied(ticket, origin, 401)

        for method, payload in (
            (METHOD, {**known, "cursor": 0}),
            (METHOD, {"threadId": ""}),
            ("orchestration.subscribeThread", known),
            ("orchestration.subscribeShell", {}),
            ("server.searchAcpRegistry", {"query": ""}),
            ("orchestration.dispatchCommand", {"threadId": THREAD, "type": "thread.delete"}),
        ):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                policy_denied(socket, method, payload)
        for method, path, body in (
            ("GET", "/api/native-projects", None),
            ("POST", "/api/native-projects/dispatch", {}),
            ("POST", f"/api/native-projects/threads/{THREAD}/runs", {}),
            ("GET", "/api/orchestration/shell", None),
            ("GET", f"/api/orchestration/threads/{THREAD}/history", None),
            ("GET", f"/api/orchestration/threads/{THREAD}/bounded", None),
        ):
            assert request(method, path, body, cookie)[0] in {403, 404}
    assert not any(fixture.iterdir()), "Disposable fixture leaked state across shutdown."

    if verify_original_schema:
        verifier = Path(__file__).with_name("verify-thread-projection-schema.mjs")
        subprocess.run(
            ["node", str(verifier)],
            input=json.dumps({"input": known, "output": projection, "error": error}),
            text=True, check=True, timeout=15,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-dormant-projection-") as temp:
        check(options.server.resolve(), Path(temp).resolve(), options.verify_original_schema)
    print("Original dormant projection verified on an isolated authenticated loopback listener.")
