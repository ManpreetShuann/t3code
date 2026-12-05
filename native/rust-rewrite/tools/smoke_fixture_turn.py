"""Verify opt-in test message dispatch, restart and retry over a real socket."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
from pathlib import Path
import subprocess
import tempfile

from websockets.exceptions import ConnectionClosedError
from websockets.sync.client import connect

from smoke_native_thread import server_for


def authenticate(address, env, writable):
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
    def open_socket():
        _, ticket = post("/api/auth/websocket-ticket/rpc", {"Cookie": cookie})
        url = f"ws://{address}/ws?orchestrationProtocol=2&wsTicket={ticket['ticket']}"
        return connect(url, origin=origin, proxy=None, open_timeout=4, close_timeout=1)

    return open_socket


def login(address, env, writable):
    return authenticate(address, env, writable)()


def rpc(socket, method, payload, rpc_id):
    socket.send(json.dumps({"_tag": "Request", "id": rpc_id, "tag": method, "payload": payload}))
    result = json.loads(socket.recv(timeout=4))
    assert result["requestId"] == rpc_id
    return result


def control(socket, tag, **fields):
    socket.send(json.dumps({"_tag": tag, **fields}))


def no_frame(socket):
    try:
        socket.recv(timeout=0.15)
        raise AssertionError("Unexpected frame with nothing ready for delivery.")
    except TimeoutError:
        pass


def collect_events(socket, subscription, count):
    items = []
    while len(items) < count:
        frame = json.loads(socket.recv(timeout=4))
        assert frame["_tag"] == "Chunk" and frame["requestId"] == subscription
        assert all(item["kind"] == "event" for item in frame["values"])
        items.extend(frame["values"])
        control(socket, "Ack", requestId=subscription)
    assert len(items) == count
    return items


def live(binary, method, command):
    with tempfile.TemporaryDirectory() as state:
        with server_for(binary, state, fixture=True, writable=True) as (address, env):
            open_socket = authenticate(address, env, True)
            with open_socket() as slow, open_socket() as fast, open_socket() as writer_a, open_socket() as writer_b:
                options = {"threadId": command["threadId"], "requestCompletionMarker": True}
                snapshot = rpc(slow, "orchestration.subscribeThread", options, "slow")
                assert snapshot["values"][0]["snapshotSequence"] == 2
                replay = rpc(fast, "orchestration.subscribeThread", {**options, "afterSequence": 1}, "fast")
                assert [item["kind"] for item in replay["values"]] == ["event", "synchronized"]
                assert replay["values"][0]["sequence"] == 2
                control(fast, "Ack", requestId="fast")

                second = {**command, "commandId": "smoke-command-2", "messageId": "smoke-user-2", "text": "Concurrent input"}
                with ThreadPoolExecutor(max_workers=2) as pool:
                    results = [
                        pool.submit(rpc, writer_a, method, command, "write-a"),
                        pool.submit(rpc, writer_b, method, second, "write-b"),
                    ]
                    receipts = [result.result()["exit"]["value"]["sequence"] for result in results]
                assert sorted(receipts) == [3, 5]

                no_frame(slow)  # No live chunk until the snapshot's own ACK.
                control(slow, "Ack", requestId="other-stream")
                no_frame(slow)
                control(slow, "Ack", requestId="slow")
                events = collect_events(slow, "slow", 4)
                assert events == collect_events(fast, "fast", 4)
                assert [item["sequence"] for item in events] == [3, 4, 5, 6]

                assert rpc(writer_a, method, command, "same")["exit"]["value"]["sequence"] == receipts[0]
                no_frame(slow)
                no_frame(fast)
                control(slow, "Interrupt", requestId="slow", interruptors=[])
                termination = json.loads(slow.recv(timeout=4))
                assert termination["requestId"] == "slow" and termination["exit"]["cause"][0]["_tag"] == "Interrupt"
                third = {**command, "commandId": "smoke-command-3", "messageId": "smoke-user-3", "text": "After cancel"}
                assert rpc(writer_a, method, third, "third")["exit"]["value"]["sequence"] == 7
                assert [item["sequence"] for item in collect_events(fast, "fast", 2)] == [7, 8]
                no_frame(slow)
                resumed = rpc(slow, "orchestration.subscribeThread", {**options, "afterSequence": 6}, "resumed")
                assert [item["sequence"] for item in resumed["values"][:-1]] == [7, 8]
                assert resumed["values"][-1] == {"kind": "synchronized"}
                control(slow, "Ack", requestId="resumed")
                no_frame(slow)  # Retained notification must not duplicate durable replay.
                return events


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
        live_events = live(binary, method, command)
        if verify_original_schema:
            checker = Path(__file__).with_name("verify-turn-schema.mjs")
            subprocess.run(["node", str(checker)], input=json.dumps({
                "input": command, "output": response["value"], "error": error, "events": replay["values"] + live_events,
            }), text=True, check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    smoke(args.server, args.verify_original_schema)
    print("Authenticated fixture turn, scope, idempotency, restart replay and live subscription checks passed.")
