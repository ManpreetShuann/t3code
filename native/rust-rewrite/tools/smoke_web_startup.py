"""Check the disposable read-only web startup transport, not the web UI.

This uses a synthetic cookie and a real loopback socket. It never supplies a
ticket to a successful browser-style upgrade. The original client itself is
not launched.
"""
import argparse
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

from websockets.exceptions import ConnectionClosedError, InvalidStatus
from websockets.sync.client import connect

from smoke_fixture_turn import control, rpc


SESSION = "/api/auth/session"
DESCRIPTOR = "/.well-known/t3/environment"
SHELL = "/api/orchestration/shell"
PROTOCOL = {"X-T3-Orchestration-Protocol": "2"}
WS_QUERY = "?orchestrationProtocol=2"


@contextmanager
def server(binary, root, startup):
    nonce = secrets.token_hex(32)
    cmd = [str(binary.resolve()), "--listen", "127.0.0.1:0",
           "--state-dir", str(root / "state"), "--test-thread-fixture"]
    if startup:
        cmd.append("--test-web-startup")
    log = root / "startup.log"
    with log.open("wb") as stderr:
        proc = subprocess.Popen(
            cmd, env={**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
            stdout=subprocess.DEVNULL, stderr=stderr,
        )
        try:
            until = time.monotonic() + 8
            while time.monotonic() < until:
                if proc.poll() is not None:
                    raise AssertionError(f"Fixture server exited with status {proc.returncode}")
                for line in log.read_text(encoding="utf-8").splitlines():
                    if line.startswith("Listening on http://127.0.0.1:"):
                        origin = line.split()[2]
                        yield origin.removeprefix("http://"), origin, nonce
                        return
                time.sleep(0.02)
            raise AssertionError("Fixture server did not report loopback readiness")
        finally:
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def request(address, method, path, *, body=None, headers=None, expected=200):
    connection = http.client.HTTPConnection(address, timeout=4)
    try:
        connection.request(method, path, json.dumps(body) if body is not None else None,
                           headers or {})
        response = connection.getresponse()
        raw = response.read(256 * 1024 + 1)
        # Do not dump request/response headers, cookies, or nonce on failure.
        assert response.status == expected, (method, path, response.status, expected)
        assert len(raw) <= 256 * 1024
        return response.headers, json.loads(raw) if raw else None
    finally:
        connection.close()


def login(address, origin, nonce):
    _, signed_out = request(address, "GET", SESSION)
    assert not signed_out["authenticated"] and "sessionId" not in signed_out
    headers, bootstrap = request(
        address, "POST", "/api/auth/browser-session", body={"credential": nonce},
        headers={"Content-Type": "application/json", "Origin": origin},
    )
    cookie_header = headers["Set-Cookie"]
    assert cookie_header and "HttpOnly" in cookie_header and "SameSite=Strict" in cookie_header
    cookie = {"Cookie": cookie_header.split(";", 1)[0]}
    _, signed_in = request(address, "GET", SESSION, headers=cookie)
    assert bootstrap["authenticated"] and signed_in["authenticated"]
    assert signed_in["sessionId"]
    assert signed_in["scopes"] == signed_in["permissions"] == ["orchestration:read"]
    assert signed_in["auth"]["sessionCookieName"] == cookie["Cookie"].split("=", 1)[0]
    return cookie, signed_out, bootstrap, signed_in


def ws(url, **kwargs):
    return connect(url, proxy=None, open_timeout=4, close_timeout=1, **kwargs)


def deny(url, codes, **kwargs):
    try:
        with ws(url, **kwargs):
            raise AssertionError(f"Expected an HTTP denial, got a WebSocket for {codes}")
    except InvalidStatus as error:
        assert error.response.status_code in codes, (error.response.status_code, codes)


def initial_config(socket, descriptor):
    options = {"omitKeybindings": True, "workspaceSnapshotsOnDemand": True}
    reply = rpc(socket, "subscribeServerConfig", options, "boot-config")
    assert reply["_tag"] == "Chunk"
    event, = reply["values"]
    assert event["type"] == "snapshot"
    assert event["config"]["environment"]["environmentId"] == descriptor["environmentId"]
    assert event["config"]["environment"]["orchestrationProtocolVersion"] == 2
    control(socket, "Ack", requestId="boot-config")
    return event


def check_no_write(socket):
    payload = {
        "threadId": "launch-check-thread", "type": "message.dispatch",
        "commandId": "web-denied-send", "messageId": "web-denied-user",
        "createdBy": "user", "creationSource": "web",
        "dispatchMode": {"type": "start_immediately"}, "attachments": [],
        "text": "This fixture must stay read-only",
    }
    try:
        response = rpc(socket, "orchestration.dispatchCommand", payload, "denied-send")
        assert response["_tag"] == "Exit" and response["exit"]["_tag"] == "Failure"
    except ConnectionClosedError as error:
        assert error.rcvd is not None and error.rcvd.code == 1008


def smoke(server_binary, verify_schema):
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        (root / "baseline").mkdir()
        (root / "browser").mkdir()
        with server(server_binary, root / "baseline", startup=False) as (address, origin, nonce):
            _, default_descriptor = request(address, "GET", DESCRIPTOR)
            assert "orchestrationProtocolVersion" not in default_descriptor
            cookie, *_ = login(address, origin, nonce)
            deny(f"ws://{address}/ws{WS_QUERY}", {401}, origin=origin,
                 additional_headers=cookie)

        with server(server_binary, root / "browser", startup=True) as (address, origin, nonce):
            _, descriptor = request(address, "GET", DESCRIPTOR)
            assert descriptor["orchestrationProtocolVersion"] == 2
            cookie, signed_out, bootstrap, signed_in = login(address, origin, nonce)
            url = f"ws://{address}/ws"
            socket_url = url + WS_QUERY
            deny(socket_url, {401}, origin=origin)
            deny(socket_url, {401}, additional_headers=cookie)
            deny(socket_url, {403}, origin="https://foreign.invalid", additional_headers=cookie)
            deny(socket_url, {403}, origin=origin,
                 additional_headers={**cookie, "Host": "foreign.invalid"})
            deny(socket_url, {403}, origin=origin,
                 additional_headers={**cookie, "Origin": origin})
            deny(socket_url, {401}, origin=origin,
                 additional_headers={"Cookie": cookie["Cookie"].split("=")[0] + "=incorrect"})
            deny(socket_url, {401}, origin=origin,
                 additional_headers={**cookie, "Authorization": "Bearer synthetic-invalid"})
            deny(socket_url, {401}, origin=origin,
                 additional_headers={**cookie, "DPoP": "synthetic-invalid"})
            deny(url, {426}, origin=origin, additional_headers=cookie)
            deny(url + "?orchestrationProtocol=1", {426}, origin=origin,
                 additional_headers=cookie)
            # An explicitly supplied invalid ticket must not fall back to cookie auth.
            for invalid_ticket in ("", "bad", "0" * 64):
                deny(socket_url + "&wsTicket=" + invalid_ticket, {401}, origin=origin,
                     additional_headers=cookie)

            _, shell_http = request(address, "GET", SHELL, headers={**cookie, **PROTOCOL})
            assert shell_http["snapshotSequence"] == 2
            thread, = shell_http["threads"]
            assert thread["id"] == "launch-check-thread" and thread["itemCount"] == 2
            options = {"requestCompletionMarker": True}
            resume_options = {**options, "afterSequence": shell_http["snapshotSequence"],
                              "knownProjectIdentities": shell_http["projectIdentities"]}
            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                config_event = initial_config(socket, descriptor)
                initial, marker = rpc(socket, "orchestration.subscribeShell", options,
                                      "boot-shell")["values"]
                assert initial["kind"] == "snapshot"
                assert initial["snapshot"] == {
                    name: value for name, value in shell_http.items() if name != "projectIdentities"
                }
                assert marker == {"kind": "synchronized"}
                control(socket, "Ack", requestId="boot-shell")
                check_no_write(socket)

            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                assert initial_config(socket, descriptor) == config_event
                replay = rpc(socket, "orchestration.subscribeShell", resume_options,
                             "resume-shell")["values"]
                assert replay == [marker], "A current cursor must not duplicate the thread row"
                control(socket, "Ack", requestId="resume-shell")
                control(socket, "Ping")
                assert json.loads(socket.recv(timeout=4)) == {"_tag": "Pong"}
            assert request(address, "GET", SHELL, headers={**cookie, **PROTOCOL})[1] == shell_http

            if verify_schema:
                subprocess.run(
                    ["node", str(Path(__file__).with_name("verify-web-startup-schema.mjs"))],
                    input=json.dumps({
                        "descriptor": descriptor, "signedOut": signed_out,
                        "bootstrap": bootstrap, "signedIn": signed_in,
                        "config": config_event, "shell": initial,
                        "defaultDescriptor": default_descriptor, "shellHttp": shell_http,
                        "shellEvents": [initial, marker],
                        "shellInputs": [options, resume_options],
                    }), text=True, check=True, timeout=15,
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    smoke(args.server, args.verify_original_schema)
    print("Read-only web fixture discovery, cookie startup, shell replay and denials passed.")
