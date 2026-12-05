"""Verify the authenticated fixture sidebar snapshot with a real local server."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_history import request_http
from smoke_fixture_turn import login, rpc
from smoke_native_thread import server_for


SHELL = "/api/orchestration/shell"
PROTOCOL = {"X-T3-Orchestration-Protocol": "2"}


def smoke(binary, verify_original_schema):
    with tempfile.TemporaryDirectory() as state:
        with server_for(binary, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            command = {
                "threadId": "launch-check-thread", "type": "message.dispatch",
                "commandId": "shell-check", "messageId": "shell-check-user",
                "createdBy": "user", "creationSource": "web",
                "dispatchMode": {"type": "start_immediately"}, "attachments": [],
                "text": "Shell test",
            }
            assert rpc(socket, "orchestration.dispatchCommand", command, "send")["exit"]["_tag"] == "Success"

        with server_for(binary, state, fixture=True) as (address, env):
            status, headers, unsigned = request_http(address, "GET", SHELL, PROTOCOL)
            assert status == 401 and headers["cache-control"] == "private, no-store"
            assert unsigned["_tag"] == "EnvironmentAuthInvalidError"
            status, headers, session = request_http(address, "POST", "/api/auth/browser-session",
                {"Content-Type": "application/json"},
                json.dumps({"credential": env["T3_NATIVE_DESKTOP_BOOTSTRAP"]}))
            assert status == 200 and session["scopes"] == ["orchestration:read"]
            cookie = {"Cookie": headers["set-cookie"].split(";", 1)[0]}
            auth = {**cookie, **PROTOCOL}
            assert request_http(address, "GET", SHELL, cookie)[0] == 426
            assert request_http(address, "GET", SHELL, {**auth, "Origin": "http://example.org"})[0] == 403
            status, headers, snapshot = request_http(address, "GET", SHELL, auth)
            assert status == 200 and headers["cache-control"] == "private, no-store"
            assert snapshot["schemaVersion"] == 2 and snapshot["snapshotSequence"] == 4
            assert snapshot["archivedThreads"] == []
            thread, = snapshot["threads"]
            project, = snapshot["projects"]
            assert thread["projectId"] == project["id"] == "launch-check-project"
            assert project["title"] == "Launch Check" and project["scripts"] == []
            assert project["repositoryIdentity"] is None
            digest = hashlib.sha256(b'["launch-check-project",null]').digest()
            assert snapshot["projectIdentities"] == base64.urlsafe_b64encode(digest).decode().rstrip("=")
            assert thread["id"] == "launch-check-thread" and thread["status"] == "idle"
            assert thread["itemCount"] == thread["visibleItemCount"] == 4
            assert thread["latestVisibleMessage"]["text"] == "Fixture reply: Shell test"
            assert thread["latestVisibleMessage"]["role"] == "assistant"
            assert thread["latestUserMessageAt"] == thread["latestUserAuthoredMessageAt"]
            assert request_http(address, "GET", SHELL + "?resumeFrom=4", auth)[2] == snapshot
            status, _, trimmed = request_http(address, "GET", SHELL + "?omitIdleSubagents=1&omitOlderSettled=1", auth)
            assert status == 200
            assert trimmed["olderSettled"]["counts"] == []
            assert trimmed["olderSettled"]["asOfSequence"] == 4
            assert trimmed["threads"] == snapshot["threads"]

        if verify_original_schema:
            subprocess.run(
                ["node", str(Path(__file__).with_name("verify-fixture-shell-schema.mjs"))],
                input=json.dumps({"snapshot": snapshot, "trimmed": trimmed, "unsigned": unsigned}),
                text=True, check=True, timeout=15,
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    opts = parser.parse_args()
    smoke(opts.server, opts.verify_original_schema)
    print("Fixture shell snapshot, protocol, cache, auth, and persisted latest-message checks passed.")
