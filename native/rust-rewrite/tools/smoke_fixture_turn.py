"""Verify opt-in test message dispatch, restart and retry over a real socket."""
import argparse
from contextlib import contextmanager
import http.client
import json
from pathlib import Path
import subprocess
import tempfile

from websockets.exceptions import ConnectionClosedError
from websockets.sync.client import connect

from smoke_native_thread import server_for


@contextmanager
def login(address, env, writable):
    host, port = address.split(":")
    origin = f"http://{address}"

    def post(path, headers, data=None):
        conn = http.client.HTTPConnection(host, int(port), timeout=4)
        try:
            conn.request("POST", path, body=data, headers={"Origin": origin, **headers})
            response = conn.getresponse()
            assert response.status == 200, f"{path} returned {response.status}"
            return response.headers, json.loads(response.read())
        finally:
            conn.close()

    headers, session = post(
        "/api/auth/browser-session", {"Content-Type": "application/json"},
        json.dumps({"credential": env["T3_NATIVE_DESKTOP_BOOTSTRAP"]}),
    )
    expected = ["orchestration:read"] + (["orchestration:operate"] if writable else [])
    assert session["scopes"] == session["permissions"] == expected
    cookie = headers["set-cookie"].split(";")[0]
    _, ticket = post("/api/auth/websocket-ticket/rpc", {"Cookie": cookie})
    url = f"ws://{address}/ws?orchestrationProtocol=2&wsTicket={ticket['ticket']}"
    with connect(url, origin=origin, proxy=None, open_timeout=4, close_timeout=1) as socket:
        yield socket


def rpc(socket, method, payload, rpc_id):
    socket.send(json.dumps({"_tag": "Request", "id": rpc_id, "tag": method, "payload": payload}))
    result = json.loads(socket.recv(timeout=4))
    assert result["requestId"] == rpc_id
    return result


def smoke(binary, verify_original_schema):
    method = "orchestration.dispatchCommand"
    command = {
        "type": "message.dispatch",
        "commandId": "smoke-command",
        "messageId": "smoke-user",
        "threadId": "launch-check-thread",
        "createdBy": "user",
        "creationSource": "web",
        "dispatchMode": {"type": "start_immediately"},
        "attachments": [],
        "text": "Synthetic input",
    }
    with tempfile.TemporaryDirectory() as state:
        with server_for(binary, state, fixture=True) as (address, env), login(address, env, False) as socket:
            try:
                rpc(socket, method, command, "denied")
                raise AssertionError("Read-only scope allowed sending a test turn.")
            except ConnectionClosedError as error:
                assert error.rcvd is not None and error.rcvd.code == 1008

        with server_for(binary, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            response = rpc(socket, method, command, "first")["exit"]
            assert response == {"_tag": "Success", "value": {"sequence": 3}}
            assert rpc(socket, method, command, "retry")["exit"] == response
            conflict = rpc(socket, method, {**command, "text": "Different"}, "conflict")["exit"]
            assert conflict["_tag"] == "Failure"
            error = conflict["cause"][0]["error"]
            assert error["_tag"] == "OrchestrationV2DispatchCommandError"
            out_of_scope = rpc(socket, method, {**command, "threadId": "other-thread"}, "wrong-thread")["exit"]
            assert out_of_scope["_tag"] == "Failure"

        with server_for(binary, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            assert rpc(socket, method, command, "after-restart")["exit"] == response
            replay = rpc(socket, "orchestration.subscribeThread", {
                "threadId": command["threadId"], "afterSequence": 2, "requestCompletionMarker": True,
            }, "replay")
            user, assistant, marker = replay["values"]
            assert user["event"]["payload"]["text"] == command["text"]
            assert assistant["event"]["payload"]["text"] == f"Fixture reply: {command['text']}"
            assert [user["sequence"], assistant["sequence"]] == [3, 4]
            assert marker == {"kind": "synchronized"}
        if verify_original_schema:
            checker = Path(__file__).with_name("verify-turn-schema.mjs")
            subprocess.run(["node", str(checker)], input=json.dumps({
                "input": command, "output": response["value"], "error": error, "events": replay["values"],
            }), text=True, check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    smoke(args.server, args.verify_original_schema)
    print("Authenticated fixture turn, scope, idempotency and restart replay checks passed.")
