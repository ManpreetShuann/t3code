"""Check fixture bounded snapshots, history cursors, and auth against a live server."""
import argparse
import base64
import http.client
import json
from pathlib import Path
import subprocess
import tempfile
from urllib.parse import urlencode

from smoke_fixture_turn import login, rpc
from smoke_native_thread import server_for

THREAD = "launch-check-thread"
PREFIX = f"/api/orchestration/threads/{THREAD}"


def request_http(address, method, path, headers=None, body=None):
    host, port = address.split(":")
    conn = http.client.HTTPConnection(host, int(port), timeout=4)
    try:
        conn.request(method, path, body=body, headers=headers or {})
        result = conn.getresponse()
        data = result.read()
        return result.status, result.headers, json.loads(data) if data else None
    finally:
        conn.close()


def wire_cursor(cursor):
    return base64.urlsafe_b64encode(json.dumps(cursor).encode()).decode().rstrip("=")


def smoke(binary, verify_original_schema):
    with tempfile.TemporaryDirectory() as state:
        with server_for(binary, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            for index in range(12):
                command = {
                    "threadId": THREAD, "type": "message.dispatch",
                    "commandId": f"history-{index}", "messageId": f"history-user-{index}",
                    "createdBy": "user", "creationSource": "web",
                    "dispatchMode": {"type": "start_immediately"}, "attachments": [],
                    "text": f"Prompt {index}",
                }
                assert rpc(socket, "orchestration.dispatchCommand", command, f"send-{index}")["exit"]["_tag"] == "Success"
            stream = rpc(socket, "orchestration.subscribeThread", {
                "threadId": THREAD, "acceptBoundedSnapshot": True,
            }, "snapshot")["values"][0]
            assert stream["kind"] == "snapshot"

        with server_for(binary, state, fixture=True) as (address, env):
            protocol = {"X-T3-Orchestration-Protocol": "2"}
            assert request_http(address, "GET", PREFIX + "/bounded", protocol)[0] == 401
            status, headers, session = request_http(address, "POST", "/api/auth/browser-session",
                {"Content-Type": "application/json"},
                json.dumps({"credential": env["T3_NATIVE_DESKTOP_BOOTSTRAP"]}))
            assert status == 200 and session["scopes"] == ["orchestration:read"]
            cookie = {"Cookie": headers["set-cookie"].split(";", 1)[0]}
            auth = {**cookie, **protocol}
            assert request_http(address, "GET", PREFIX + "/bounded", cookie)[0] == 426
            assert request_http(address, "GET", PREFIX + "/bounded", {**auth, "Origin": "http://example.org"})[0] == 403
            status, headers, snapshot = request_http(address, "GET", PREFIX + "/bounded", auth)
            assert status == 200 and headers["cache-control"] == "private, no-store"
            assert {**snapshot, "kind": "snapshot"} == stream
            assert snapshot["snapshotSequence"] == 26
            assert snapshot["latestLocalTurnOrdinal"] == 26
            assert snapshot["hasMoreHistory"]
            assert len(snapshot["projection"]["visibleTurnItems"]) == 20
            cursor = snapshot["historyCursor"]
            decoded = json.loads(base64.urlsafe_b64decode(cursor + "=" * (-len(cursor) % 4)))
            assert decoded == {
                "v": 1, "seq": 26, "st": THREAD,
                "si": "fixture-item:history-user-2", "p": 6, "o": 7,
            }
            status, _, page = request_http(address, "GET", PREFIX + "/history?" + urlencode({"cursor": cursor}), auth)
            assert status == 200
            assert page["snapshotSequence"] == 26
            assert page["nextCursor"] is None and not page["hasMoreHistory"]
            assert len(page["items"]) == 6
            assert page["items"][-1]["item"]["text"] == "Fixture reply: Prompt 1"
            assert [item["position"] for item in page["items"]] == list(range(6))
            status, _, compact = request_http(address, "GET", PREFIX + "/bounded?compactTurnItems=1", auth)
            assert status == 200 and compact["turnItemsOmitLocalVisible"]
            assert compact["projection"]["turnItems"] == []
            assert compact["projection"]["visibleTurnItems"] == snapshot["projection"]["visibleTurnItems"]

            path = PREFIX + "/history?"
            inclusive = wire_cursor({**decoded, "inclusive": True})
            query = {"cursor": inclusive, "view": "conversation", "throughEntryId": "history-user-2"}
            status, _, targeted = request_http(address, "GET", path + urlencode(query), auth)
            assert status == 200 and len(targeted["items"]) == 1
            assert targeted["items"][0]["item"]["text"] == "Prompt 2"
            assert targeted["hasMoreHistory"]
            assert targeted["nextCursor"] == cursor

            status, _, invalid = request_http(address, "GET", path + "cursor=bad", auth)
            assert status == 400 and invalid["reason"] == "invalid_history_cursor"
            status, _, missing = request_http(address, "GET", "/api/orchestration/threads/missing/history?" + urlencode({"cursor": cursor}), auth)
            assert status == 404 and missing["reason"] == "thread_not_found"

        if verify_original_schema:
            checker = Path(__file__).with_name("verify-fixture-history-schema.mjs")
            subprocess.run(["node", str(checker)], input=json.dumps({
                "snapshot": snapshot, "compact": compact, "page": page, "targeted": targeted,
                "invalid": invalid, "missing": missing, "stream": stream,
            }), text=True, check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    opts = parser.parse_args()
    smoke(opts.server, opts.verify_original_schema)
    print("Fixture HTTP history, bounded snapshots, authorization, and cursor edge cases passed.")
