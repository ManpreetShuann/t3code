"""Exercise authenticated low-volume fixture shell streams and resume fallback."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import authenticate, collect_events, control, no_frame, rpc
from smoke_native_thread import server_for

METHOD = "orchestration.subscribeShell"


def recv(socket):
    return json.loads(socket.recv(timeout=4))


def send_turn(writer, suffix):
    payload = {
        "threadId": "launch-check-thread", "type": "message.dispatch",
        "commandId": f"shell-stream-{suffix}", "messageId": f"shell-stream-user-{suffix}",
        "createdBy": "user", "creationSource": "web",
        "dispatchMode": {"type": "start_immediately"}, "attachments": [],
        "text": f"Shell {suffix}",
    }
    return rpc(writer, "orchestration.dispatchCommand", payload, f"send-{suffix}")["exit"]


def smoke(server, verify_schema):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=True, writable=True) as (address, env):
            open_socket = authenticate(address, env, True)
            with open_socket() as observer, open_socket() as writer:
                options = {"requestCompletionMarker": True, "omitOlderSettled": True}
                shell = rpc(observer, METHOD, options, "shell")
                initial, marker = shell["values"]
                assert initial["kind"] == "snapshot" and marker == {"kind": "synchronized"}
                snapshot = initial["snapshot"]
                assert snapshot["snapshotSequence"] == 2 and snapshot["olderSettled"]["counts"] == []
                assert snapshot["threads"][0]["title"] == "Release launch check"
                assert snapshot["projects"][0]["title"] == "Launch Check"

                # Keep shell unacknowledged while letting the thread stream advance.
                rpc(observer, "orchestration.subscribeThread", {"threadId": "launch-check-thread"}, "thread")
                control(observer, "Ack", requestId="thread")
                assert send_turn(writer, "first")["value"]["sequence"] == 3
                assert [event["sequence"] for event in collect_events(observer, "thread", 2)] == [3, 4]
                no_frame(observer)
                control(observer, "Ack", requestId="shell")
                update = recv(observer)
                assert update["requestId"] == "shell"
                delta, = update["values"]
                assert delta["kind"] == "thread.updated" and delta["location"] == "active"
                assert delta["sequence"] == 4 and delta["thread"]["itemCount"] == 4
                assert delta["thread"]["latestVisibleMessage"]["text"] == "Fixture reply: Shell first"
                control(observer, "Ack", requestId="shell")
                control(observer, "Interrupt", requestId="shell", interruptors=[])
                assert recv(observer)["exit"]["cause"][0]["_tag"] == "Interrupt"
                control(observer, "Interrupt", requestId="thread", interruptors=[])
                assert recv(observer)["exit"]["cause"][0]["_tag"] == "Interrupt"

                fallback_options = {"afterSequence": 2, "httpSnapshotFallback": True}
                assert rpc(observer, METHOD, fallback_options, "fallback")["values"] == [{"kind": "snapshot-required"}]
                control(observer, "Ack", requestId="fallback")
                assert recv(observer)["_tag"] == "Exit"

                digest = hashlib.sha256(b'["launch-check-project",null]').digest()
                resume = {"afterSequence": 4, "knownProjectIdentities": base64.urlsafe_b64encode(digest).decode().rstrip("="),
                          "requestCompletionMarker": True}
                assert rpc(observer, METHOD, resume, "resume")["values"] == [marker]
                control(observer, "Ack", requestId="resume")
                assert send_turn(writer, "second")["value"]["sequence"] == 5
                resumed = recv(observer)
                assert resumed["requestId"] == "resume"
                assert [event["sequence"] for event in resumed["values"]] == [6]
                assert resumed["values"][0]["thread"]["latestVisibleMessage"]["text"] == "Fixture reply: Shell second"

        if verify_schema:
            subprocess.run(
                ["node", str(Path(__file__).with_name("verify-shell-stream-schema.mjs"))],
                input=json.dumps({"inputs": [options, fallback_options, resume], "items": [
                    initial, marker, delta, {"kind": "snapshot-required"}, *resumed["values"],
                ]}), text=True, check=True, timeout=15,
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    options = parser.parse_args()
    smoke(options.server, options.verify_original_schema)
    print("Fixture shell stream snapshot, ACK isolation, live update, fallback, and exact-head resume passed.")
