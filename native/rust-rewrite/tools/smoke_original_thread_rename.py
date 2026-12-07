"""Verify original title writes and reads against disposable native metadata."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

from websockets.exceptions import ConnectionClosedError, InvalidStatus
from websockets.sync.client import connect

from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, command, expect, sign_in

TICKETS = "/api/auth/websocket-ticket/rpc"
TAG = "orchestration.dispatchCommand"
TITLES = "orchestration.getThreadTitles"
LINKS = "orchestration.getThreadLinkMetadata"
TITLE = "thread.metadata.update"
SYNTHETIC_SECRET = "only-a-generated-extra-field-sentinel"


@contextmanager
def launch(server, state, *, enabled):
    nonce = secrets.token_hex(32)
    args = [str(server), "--listen", "127.0.0.1:0", "--native-project-metadata",
            "--state-dir", str(state)]
    if enabled:
        args.append("--enable-project-rpc-title-compat")
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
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
            with closing(http.client.HTTPConnection(address, timeout=4)) as connection:
                connection.request(method, route, body=payload, headers=actual)
                response = connection.getresponse()
                raw = response.read(262_145)
                assert len(raw) <= 262_144
                assert all(value.encode() not in raw for value in (nonce, str(state), SYNTHETIC_SECRET))
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, origin


def mint(request, cookie, origin):
    ticket = expect(request("POST", TICKETS, headers=cookie), 200)["ticket"]
    assert isinstance(ticket, str) and ticket.isascii() and ticket.isalnum()
    address = origin.removeprefix("http://")
    return f"ws://{address}/ws?orchestrationProtocol=2&wsTicket={ticket}"


def open_socket(url, origin, **params):
    return connect(url, origin=origin, proxy=None, open_timeout=4, close_timeout=1, **params)


def expect_upgrade_denied(url, origin, status, **params):
    try:
        with open_socket(url, origin, **params):
            raise AssertionError(f"Expected HTTP {status} at the RPC upgrade.")
    except InvalidStatus as error:
        assert error.response.status_code == status, "Wrong status for the denied RPC upgrade."


def read_reply(socket, request_id):
    raw = socket.recv(timeout=4)
    assert SYNTHETIC_SECRET not in raw, "RPC rejected input reflected untrusted fields."
    reply = json.loads(raw)
    assert reply["_tag"] == "Exit" and reply["requestId"] == request_id
    return reply["exit"]


def call(socket, tag, payload, request_id, **metadata):
    socket.send(json.dumps({
        "_tag": "Request", "id": request_id, "tag": tag, "payload": payload, "headers": [],
        **metadata,
    }))
    return read_reply(socket, request_id)


def write(socket, payload, request_id, **metadata):
    return call(socket, TAG, payload, request_id, **metadata)


def assert_labels(socket, requested, project, expected, label):
    payload = {"threadIds": requested}
    assert call(socket, TITLES, payload, f"{label}-titles") == {
        "_tag": "Success", "value": expected,
    }
    assert call(socket, LINKS, payload, f"{label}-links") == {
        "_tag": "Success",
        "value": {thread: {"title": title, "projectId": project}
                  for thread, title in expected.items()},
    }


def expect_policy_closed(socket, payload):
    try:
        write(socket, payload, "policy-denied")
        raise AssertionError("A command outside the route scope reached dispatch.")
    except ConnectionClosedError as error:
        assert error.rcvd is not None and error.rcvd.code == 1008


def typed_error(reply, command_id):
    assert reply["_tag"] == "Failure" and len(reply["cause"]) == 1
    cause, = reply["cause"]
    assert cause["_tag"] == "Fail"
    error = cause["error"]
    assert set(error) == {"_tag", "commandId", "commandType", "message"}
    assert error["_tag"] == "OrchestrationV2DispatchCommandError"
    assert error["commandId"] == command_id and error["commandType"] == TITLE
    assert isinstance(error["message"], str) and error["message"] and error["message"].isprintable()
    return error


def assert_state(request, cookie, sequence, project, expected_titles):
    snapshot = expect(request("GET", CATALOG, headers=cookie), 200)
    assert snapshot["sequence"] == sequence
    assert [(row["id"], row["title"]) for row in snapshot["projects"]] == [
        (project, "Generated title compatibility project"),
    ]
    assert {row["id"]: row["title"] for row in snapshot["threads"]} == expected_titles
    assert all(row["projectId"] == project and row["archivedSequence"] is None
               for row in snapshot["threads"])
    return snapshot


def smoke(server, state, verify_schema):
    project, thread, neighbor, missing_label = (str(uuid4()) for _ in range(4))
    initial_titles = {thread: "Generated initial title", neighbor: "Untouched generated neighbor"}
    name = "Generated renamed café"
    rpc_rename = command(TITLE, threadId=thread, title=name)
    rest_rename = command(TITLE, threadId=thread, title="Generated later native title")

    with launch(server, state, enabled=False) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        assert expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated title compatibility project",
        ), cookie), 200) == {"sequence": 1}
        for sequence, (thread_id, title) in enumerate(initial_titles.items(), start=2):
            assert expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread_id, title=title,
            ), cookie), 200) == {"sequence": sequence}
        before = assert_state(request, cookie, 3, project, initial_titles)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, rpc_rename)
        for method in (TITLES, LINKS):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                try:
                    call(socket, method, {"threadIds": [thread]}, "disabled-read")
                    raise AssertionError("The default metadata listener exposed a scoped read.")
                except ConnectionClosedError as error:
                    assert error.rcvd is not None and error.rcvd.code == 1008
        assert assert_state(request, cookie, 3, project, initial_titles) == before

    with launch(server, state, enabled=True) as (request, nonce, origin):
        expect(request("POST", TICKETS), 401)
        cookie = sign_in(request, nonce, True)
        for bad in (
            {"Origin": None}, {"Origin": f"{origin}/"}, {"Origin": "https://other.invalid"},
            {"Host": "other.invalid"},
        ):
            expect(request("POST", TICKETS, headers={**cookie, **bad}), 403)

        url = mint(request, cookie, origin)
        expect_upgrade_denied(url, "https://other.invalid", 403)
        expect_upgrade_denied(url, None, 403)
        without_ticket = url.split("&wsTicket=", 1)[0]
        expect_upgrade_denied(without_ticket, origin, 401)
        expect_upgrade_denied(without_ticket, origin, 401, additional_headers=cookie)
        expected_rpc = {"_tag": "Success", "value": {"sequence": 4}}
        expected_rest = {"_tag": "Success", "value": {"sequence": 5}}
        with open_socket(url, origin) as socket:
            # The original transport carries a title string. Verify the exact
            # saved title and shared fingerprint normalization through REST.
            assert write(socket, {**rpc_rename, "title": f"  {name}  "}, "rename") == expected_rpc
            after_rpc = assert_state(request, cookie, 4, project, {**initial_titles, thread: name})
            assert_labels(socket, [thread, missing_label, thread], project,
                          {thread: name}, "immediate")
            assert write(socket, rpc_rename, "same-rpc", traceId="generated-trace",
                         spanId="generated-span", sampled=False) == expected_rpc
            assert expect(request("POST", DISPATCH, rpc_rename, cookie), 200) == {"sequence": 4}
            changed = {**rpc_rename, "title": "Conflict replacement"}
            error = typed_error(write(socket, changed, "mismatch-rpc"), rpc_rename["commandId"])
            expect(request("POST", DISPATCH, changed, cookie), 409)

            for index, extra in enumerate((
                {"branch": None},
                {"worktreePath": f"/{SYNTHETIC_SECRET}"},
                {"expectedWorktreePath": None},
                {"regenerateTitle": False},
                {"expectedEmpty": False},
                {"continuation": {"messageId": str(uuid4()), "text": SYNTHETIC_SECRET}},
                {"limitRecovery": None},
                {"linkedPullRequest": None},
                {"tool": SYNTHETIC_SECRET},
                {"title": None},
                {"title": " "},
            )):
                invalid = {**rpc_rename, "commandId": str(uuid4()), **extra}
                typed_error(write(socket, invalid, f"invalid-{index}"), invalid["commandId"])
            repeated_title = {**rpc_rename, "commandId": str(uuid4())}
            envelope = json.dumps({
                "_tag": "Request", "id": "same-title-key-twice", "tag": TAG, "headers": [],
            })
            duplicate = json.dumps(repeated_title)[:-1] + ',"title":' + json.dumps(SYNTHETIC_SECRET)
            socket.send(envelope[:-1] + ',"payload":' + duplicate + "}}")
            typed_error(read_reply(socket, "same-title-key-twice"), repeated_title["commandId"])

            invalid_envelope = {**rpc_rename, "commandId": str(uuid4())}
            typed_error(write(socket, invalid_envelope, "invalid-envelope", tool=SYNTHETIC_SECRET),
                        invalid_envelope["commandId"])

            missing = {**rpc_rename, "threadId": str(uuid4()), "commandId": str(uuid4())}
            typed_error(write(socket, missing, "missing-thread"), missing["commandId"])
            assert assert_state(request, cookie, 4, project, {
                **initial_titles, thread: name,
            }) == after_rpc

            assert expect(request("POST", DISPATCH, rest_rename, cookie), 200) == {"sequence": 5}
            assert write(socket, rest_rename, "replay-rest") == expected_rest
            assert write(socket, rpc_rename, "replay-older-rpc") == expected_rpc
        expect_upgrade_denied(url, origin, 401)
        # Other original orchestration commands still have no authority.
        for denied in (
            command("thread.archive", threadId=thread),
            {**rpc_rename, "commandId": "not-a-generated-uuid"},
        ):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                expect_policy_closed(socket, denied)
        final = assert_state(request, cookie, 5, project, {**initial_titles,
                             thread: rest_rename["title"]})

    with launch(server, state, enabled=True) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        assert assert_state(request, cookie, 5, project, {**initial_titles,
                            thread: rest_rename["title"]}) == final
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, rpc_rename, "restart-rpc") == expected_rpc
            assert write(socket, rest_rename, "restart-rest") == expected_rest
            typed_error(write(socket, {**rest_rename, "title": "Changed on restart"},
                              "restart-conflict"), rest_rename["commandId"])
        assert expect(request("POST", DISPATCH, rpc_rename, cookie), 200) == {"sequence": 4}
        assert assert_state(request, cookie, 5, project, {**initial_titles,
                            thread: rest_rename["title"]}) == final
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert_labels(socket, [neighbor, thread, missing_label], project,
                          {**initial_titles, thread: rest_rename["title"]}, "reopened")
        assert expect(request("POST", DISPATCH, command("thread.archive", threadId=thread),
                              cookie), 200) == {"sequence": 6}

    with launch(server, state, enabled=True) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert_labels(socket, [thread, missing_label], project,
                          {thread: rest_rename["title"]}, "archived-reopened")
        assert expect(request("GET", CATALOG, headers=cookie), 200)["sequence"] == 6

    if verify_schema:
        checker = Path(__file__).with_name("verify-turn-schema.mjs")
        subprocess.run(
            ["node", str(checker)], text=True, check=True, timeout=15, capture_output=True,
            input=json.dumps({"input": rpc_rename, "output": expected_rpc["value"],
                              "error": error, "events": []}),
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-thread-title-rpc-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.verify_original_schema)
    print("Original title writes and scoped label reads verified over one-use loopback tickets.")
