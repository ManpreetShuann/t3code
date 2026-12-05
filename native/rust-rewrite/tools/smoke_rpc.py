"""Smoke-test a disposable Rust server over HTTP and a real WebSocket.

Requires websockets 16.0. Usage: python3 tools/smoke_rpc.py PATH_TO_SERVER
"""
import argparse
import datetime
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from websockets.exceptions import ConnectionClosedError, InvalidStatus
from websockets.sync.client import connect


def run(binary, verify_original_schema=False):
    with tempfile.TemporaryDirectory() as state:
        nonce = secrets.token_hex(32)
        proc = subprocess.Popen(
            [str(binary.resolve()), "--listen", "127.0.0.1:0", "--state-dir", state],
            env={**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            line = proc.stderr.readline()
            origin = line.split()[2]
            host, port = origin.removeprefix("http://").split(":")
            socket_url = f"ws://{host}:{port}/ws"

            def request(method, path, data=None, headers=None):
                connection = http.client.HTTPConnection(host, int(port), timeout=5)
                try:
                    connection.request(method, path, data, headers or {})
                    response = connection.getresponse()
                    return response.status, response.headers, response.read()
                finally:
                    connection.close()

            def status(url, status_code, **kwargs):
                try:
                    with connect(url, proxy=None, open_timeout=4, close_timeout=1, **kwargs):
                        raise AssertionError(f"Expected HTTP {status_code} for upgrade")
                except InvalidStatus as error:
                    assert error.response.status_code == status_code

            endpoint = "/api/auth/websocket-ticket/rpc"
            assert request("POST", endpoint)[0] == 401
            code, headers, _ = request(
                "POST", "/api/auth/browser-session", json.dumps({"credential": nonce}),
                {"Content-Type": "application/json", "Origin": origin},
            )
            assert code == 200
            cookie = headers["set-cookie"].split(";")[0]
            assert request("POST", endpoint, headers={"Cookie": cookie, "Origin": "https://foreign.example"})[0] == 403
            code, headers, body = request("POST", endpoint, headers={"Cookie": cookie})
            assert code == 200
            assert headers["cache-control"] == "private, no-store"
            ticket = json.loads(body)
            datetime.datetime.fromisoformat(ticket["expiresAt"])
            status(f"{socket_url}?wsTicket={ticket['ticket']}", 426)
            status(f"{socket_url}?orchestrationProtocol=2", 401)
            url = f"{socket_url}?orchestrationProtocol=2&wsTicket={ticket['ticket']}"
            status(url, 403, origin="https://foreign.example")
            with connect(url, origin=origin, proxy=None, open_timeout=4, close_timeout=1) as socket:
                socket.send(json.dumps({
                    "_tag": "Request", "id": "config", "tag": "subscribeServerConfig",
                    "payload": {"omitKeybindings": True, "workspaceSnapshotsOnDemand": True},
                }))
                snapshot = json.loads(socket.recv(timeout=4))
                assert snapshot["_tag"] == "Chunk" and snapshot["requestId"] == "config"
                event = snapshot["values"][0]
                assert event["version"] == 1 and event["type"] == "snapshot"
                config = event["config"]
                assert config["providers"] == config["keybindings"] == []
                assert config["auth"]["sessionCookieName"] == cookie.split("=")[0]
                assert "orchestrationProtocolVersion" not in config["environment"]
                if verify_original_schema:
                    checker = Path(__file__).with_name("verify-config-schema.mjs")
                    subprocess.run(["node", str(checker)], input=json.dumps(event), text=True, check=True, timeout=15)
                socket.send(json.dumps({"_tag":"Ack","requestId":"config"}))
                socket.send(json.dumps({
                    "_tag": "Request", "id": "get-config", "tag": "server.getConfig", "payload": {},
                }))
                get_config = json.loads(socket.recv(timeout=4))
                assert get_config["requestId"] == "get-config"
                assert get_config["exit"]["value"] == config
                socket.send(json.dumps({"_tag":"Interrupt","requestId":"config","interruptors":[]}))
                interrupted = json.loads(socket.recv(timeout=4))
                assert interrupted["requestId"] == "config"
                assert interrupted["exit"]["cause"][0]["_tag"] == "Interrupt"
                socket.send(json.dumps({"_tag": "Ping"}))
                assert json.loads(socket.recv(timeout=4)) == {"_tag": "Pong"}
                socket.send(json.dumps({
                    "_tag": "Request", "id": "1", "tag": "server.probe", "payload": {},
                }))
                reply = json.loads(socket.recv(timeout=4))
                assert reply["_tag"] == "Exit"
                assert reply["requestId"] == "1"
                assert reply["exit"]["_tag"] == "Success"
                datetime.datetime.fromisoformat(reply["exit"]["value"]["serverTime"])
                socket.send(json.dumps({
                    "_tag": "Request", "id": "2", "tag": "projects.writeFile", "payload": {},
                }))
                try:
                    socket.recv(timeout=4)
                    raise AssertionError("Unsupported mutation was not rejected")
                except ConnectionClosedError as error:
                    assert error.rcvd is not None and error.rcvd.code == 1008
            status(url, 401, origin=origin)
            for _ in range(32):
                assert request("POST", endpoint, headers={"Cookie": cookie})[0] == 200
            assert request("POST", endpoint, headers={"Cookie": cookie})[0] == 429
            print("Loopback ticket, config snapshot, probe, heartbeat, origin and replay checks passed.")
        finally:
            proc.terminate()
            proc.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server_binary", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    run(args.server_binary, args.verify_original_schema)
