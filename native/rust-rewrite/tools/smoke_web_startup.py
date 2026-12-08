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
PROJECTS = "/api/projects"
THREAD_DETAIL = "/api/orchestration/threads/launch-check-thread"
TRANSCRIPT = THREAD_DETAIL + "/transcript"
SERVER_SETTINGS = Path(__file__).resolve().parents[1] / "server/fixtures/read-only-server-settings.json"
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


def initial_lifecycle(socket, descriptor, shell_http, request_id):
    reply = rpc(socket, "subscribeServerLifecycle", {}, request_id)
    assert reply["_tag"] == "Chunk"
    event, = reply["values"]
    thread, = shell_http["threads"]
    assert event == {
        "version": 1, "sequence": 1, "type": "welcome",
        "payload": {
            "environment": descriptor, "cwd": "/tmp/t3-launch-check-workspace",
            "projectName": "Launch Check", "bootstrapThreadId": thread["id"],
            "bootstrapProjectId": thread["projectId"],
        },
    }
    control(socket, "Ack", requestId=request_id)
    # Ping is processed after Ack. No additional event (particularly no
    # synthetic ready) or terminal response may precede the Pong.
    control(socket, "Ping")
    assert json.loads(socket.recv(timeout=4)) == {"_tag": "Pong"}
    return event


def interrupt_lifecycle(socket, request_id):
    control(socket, "Interrupt", requestId=request_id, interruptors=[])
    reply = json.loads(socket.recv(timeout=4))
    assert reply["_tag"] == "Exit" and reply["requestId"] == request_id
    assert reply["exit"]["_tag"] == "Failure"
    assert [item["_tag"] for item in reply["exit"]["cause"]] == ["Interrupt"]


def check_rpc_policy(socket, method, request_id, payload):
    try:
        rpc(socket, method, payload, request_id)
    except ConnectionClosedError as error:
        assert error.rcvd is not None and error.rcvd.code == 1008
    else:
        raise AssertionError(f"Unsupported {method} request did not close with policy denial")


def check_ticket_rpc_scope(address, origin, cookie):
    def open_ticket():
        _, grant = request(address, "POST", "/api/auth/websocket-ticket/rpc",
                           headers={**cookie, "Origin": origin})
        return ws(f"ws://{address}/ws{WS_QUERY}&wsTicket={grant['ticket']}", origin=origin)

    with open_ticket() as socket:
        check_rpc_policy(socket, "subscribeServerLifecycle", "ticket-lifecycle", {})
    # A read-scoped ticket in the synthetic thread fixture already supports
    # the fixed read-only settings response, but never a settings mutation.
    with open_ticket() as socket:
        fixture_settings(socket, "ticket-read-settings")
        check_rpc_policy(socket, "server.updateSettings", "ticket-write-settings",
                         {"patch": {"defaultTheme": "dark"}})


def fixture_settings(socket, request_id):
    reply = rpc(socket, "server.getSettings", {}, request_id)
    assert reply["_tag"] == "Exit" and reply["exit"]["_tag"] == "Success"
    settings = reply["exit"]["value"]
    assert settings == json.loads(SERVER_SETTINGS.read_text(encoding="utf-8"))
    return settings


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
            request(address, "GET", PROJECTS, headers={**cookie, "Origin": origin}, expected=404)
            request(address, "GET", TRANSCRIPT, headers={**cookie, **PROTOCOL, "Origin": origin},
                    expected=404)
            request(address, "GET", THREAD_DETAIL,
                    headers={**cookie, **PROTOCOL, "Origin": origin}, expected=404)
            deny(f"ws://{address}/ws{WS_QUERY}", {401}, origin=origin,
                 additional_headers=cookie)
            check_ticket_rpc_scope(address, origin, cookie)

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

            check_ticket_rpc_scope(address, origin, cookie)

            _, shell_http = request(address, "GET", SHELL, headers={**cookie, **PROTOCOL})
            assert shell_http["snapshotSequence"] == 2
            thread, = shell_http["threads"]
            assert thread["id"] == "launch-check-thread" and thread["itemCount"] == 2
            project_headers, projects = request(
                address, "GET", PROJECTS, headers={**cookie, "Sec-Fetch-Site": "same-origin"},
            )
            assert "no-store" in project_headers["Cache-Control"]
            project, = projects["projects"]
            assert project["id"] == thread["projectId"]
            assert project["title"] == "Launch Check"
            assert isinstance(projects["updatedAt"], str) and projects["updatedAt"]
            request(address, "GET", PROJECTS, headers={"Origin": origin}, expected=401)
            request(address, "GET", PROJECTS,
                    headers={**cookie, "Origin": "https://foreign.invalid"}, expected=403)
            transcript_headers, transcript = request(
                address, "GET", TRANSCRIPT,
                headers={**cookie, **PROTOCOL, "Sec-Fetch-Site": "same-origin"},
            )
            assert "no-store" in transcript_headers["Cache-Control"]
            assert transcript["threadId"] == thread["id"]
            assert transcript["title"] == "Release launch check"
            assert [row["item"]["type"] for row in transcript["items"]] == [
                "user_message", "assistant_message",
            ]
            for position, row in enumerate(transcript["items"]):
                assert row["position"] == position and row["visibility"] == "local"
                assert row["sourceThreadId"] == thread["id"]
                assert row["sourceItemId"] == row["item"]["id"]
            request(address, "GET", TRANSCRIPT, headers={**PROTOCOL, "Origin": origin}, expected=401)
            request(address, "GET", TRANSCRIPT, headers={**cookie, "Origin": origin}, expected=426)
            _, missing = request(
                address, "GET", TRANSCRIPT.replace("launch-check-thread", "not-approved"),
                headers={**cookie, **PROTOCOL, "Origin": origin}, expected=404,
            )
            assert missing["reason"] == "thread_not_found"
            detail_headers, detail = request(
                address, "GET", THREAD_DETAIL,
                headers={**cookie, **PROTOCOL, "Sec-Fetch-Site": "same-origin"},
            )
            assert "no-store" in detail_headers["Cache-Control"]
            assert set(detail) == {"snapshotSequence", "projection"}
            assert detail["snapshotSequence"] == shell_http["snapshotSequence"]
            projection = detail["projection"]
            assert projection["thread"]["id"] == transcript["threadId"]
            assert projection["thread"]["projectId"] == project["id"]
            assert projection["thread"]["title"] == transcript["title"]
            assert projection["updatedAt"] == transcript["updatedAt"]
            assert projection["visibleTurnItems"] == transcript["items"]
            assert projection["turnItems"] == [row["item"] for row in transcript["items"]]
            request(address, "GET", THREAD_DETAIL,
                    headers={**PROTOCOL, "Origin": origin}, expected=401)
            request(address, "GET", THREAD_DETAIL,
                    headers={**cookie, **PROTOCOL, "Origin": "https://foreign.invalid"}, expected=403)
            request(address, "GET", THREAD_DETAIL,
                    headers={**cookie, "Origin": origin}, expected=426)
            request(address, "HEAD", THREAD_DETAIL,
                    headers={**cookie, **PROTOCOL, "Origin": origin}, expected=405)
            for name in ("not-approved", "%6caunch-check-thread", "launch-check-thread%20"):
                _, missing = request(
                    address, "GET", THREAD_DETAIL.replace("launch-check-thread", name),
                    headers={**cookie, **PROTOCOL, "Origin": origin}, expected=404,
                )
                assert missing["reason"] == "thread_not_found"
            options = {"requestCompletionMarker": True}
            resume_options = {**options, "afterSequence": shell_http["snapshotSequence"],
                              "knownProjectIdentities": shell_http["projectIdentities"]}
            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                config_event = initial_config(socket, descriptor)
                settings = fixture_settings(socket, "boot-settings")
                welcome = initial_lifecycle(socket, descriptor, shell_http, "boot-lifecycle")
                initial, marker = rpc(socket, "orchestration.subscribeShell", options,
                                      "boot-shell")["values"]
                assert initial["kind"] == "snapshot"
                assert initial["snapshot"] == {
                    name: value for name, value in shell_http.items() if name != "projectIdentities"
                }
                assert marker == {"kind": "synchronized"}
                control(socket, "Ack", requestId="boot-shell")
                interrupt_lifecycle(socket, "boot-lifecycle")
                resubscribed = initial_lifecycle(socket, descriptor, shell_http, "next-lifecycle")
                assert resubscribed == welcome
                check_no_write(socket)

            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                assert initial_config(socket, descriptor) == config_event
                assert fixture_settings(socket, "reconnect-settings") == settings
                reconnected = initial_lifecycle(socket, descriptor, shell_http, "reconnect-lifecycle")
                assert reconnected == welcome
                replay = rpc(socket, "orchestration.subscribeShell", resume_options,
                             "resume-shell")["values"]
                assert replay == [marker], "A current cursor must not duplicate the thread row"
                control(socket, "Ack", requestId="resume-shell")
                control(socket, "Ping")
                assert json.loads(socket.recv(timeout=4)) == {"_tag": "Pong"}
            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                assert initial_lifecycle(socket, descriptor, shell_http, "first-lifecycle") == welcome
                assert initial_lifecycle(socket, descriptor, shell_http, "second-lifecycle") == welcome
                interrupt_lifecycle(socket, "first-lifecycle")
                assert initial_lifecycle(socket, descriptor, shell_http, "first-lifecycle") == welcome
                # The second subscription is still active despite interrupting
                # the first. Reusing its ID must be rejected.
                check_rpc_policy(socket, "subscribeServerLifecycle", "second-lifecycle", {})
            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                check_rpc_policy(socket, "subscribeServerLifecycle", "malformed-lifecycle",
                                 {"afterSequence": 1})
            for invalid in (None, [], {"extra": True}):
                with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                    check_rpc_policy(socket, "server.getSettings", "malformed-settings", invalid)
            with ws(socket_url, origin=origin, additional_headers=cookie) as socket:
                check_rpc_policy(socket, "server.updateSettings", "denied-settings-write",
                                 {"patch": {"defaultTheme": "dark"}})
            assert request(address, "GET", SHELL, headers={**cookie, **PROTOCOL})[1] == shell_http

            if verify_schema:
                subprocess.run(
                    ["node", str(Path(__file__).with_name("verify-web-startup-schema.mjs"))],
                    input=json.dumps({
                        "descriptor": descriptor, "signedOut": signed_out,
                        "bootstrap": bootstrap, "signedIn": signed_in,
                        "config": config_event, "shell": initial,
                        "defaultDescriptor": default_descriptor, "shellHttp": shell_http,
                        "shellEvents": [initial, marker], "threadDetail": detail,
                        "shellInputs": [options, resume_options],
                        "lifecycle": [welcome, resubscribed, reconnected],
                        "settingsRequest": {}, "settings": settings,
                    }), text=True, check=True, timeout=15,
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    smoke(args.server, args.verify_original_schema)
    print("Read-only web fixture discovery, cookie startup, lifecycle, settings, project snapshot, full thread and transcript, shell replay and denials passed.")
