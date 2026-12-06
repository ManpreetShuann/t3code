"""Verify disposable native project conversations over authenticated loopback."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, LOGIN, command, expect

SCOPE = "native-projects:synthetic-chat"
REPLY_PREFIX = "ACP fixture: "
PAGE_SIZE = 8
MAX_RESPONSE = 64 * 1024


def path(thread_id):
    return f"{CATALOG}/threads/{thread_id}/turns"


@contextmanager
def launch(binary, state, enabled):
    nonce = secrets.token_hex(32)
    argv = [str(binary), "--listen", "127.0.0.1:0", "--state-dir", str(state),
            "--native-project-metadata"]
    if enabled:
        argv.append("--enable-synthetic-project-chat")
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    with listener(argv, env, DEFAULT_READY, nonce, state) as address:
        origin = f"http://{address}"

        def request(method, route, body=None, headers=None):
            actual = {"Origin": origin}
            if body is not None:
                actual["Content-Type"] = "application/json"
            for name, value in (headers or {}).items():
                if value is None:
                    actual.pop(name, None)
                else:
                    actual[name] = value
            data = json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=8)) as conn:
                conn.request(method, route, data, actual)
                response = conn.getresponse()
                raw = response.read(MAX_RESPONSE + 1)
                assert len(raw) <= MAX_RESPONSE, "Unexpectedly large project chat response."
                assert nonce.encode() not in raw and str(state).encode() not in raw
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, address


def login(request, nonce, enabled):
    result = request("POST", LOGIN, {"credential": nonce})
    info = expect(result, 200)
    assert info["authenticated"] is True
    assert "native-projects:write" in info["scopes"]
    assert (SCOPE in info["scopes"]) == enabled
    cookie = result[2].get("Set-Cookie")
    assert cookie and "HttpOnly" in cookie and "SameSite=Strict" in cookie
    return {"Cookie": cookie.split(";", 1)[0]}


def send(text):
    return {"commandId": str(uuid4()), "text": text}


def turn(ordinal, payload):
    return {
        "ordinal": ordinal,
        **payload,
        "reply": REPLY_PREFIX + payload["text"],
    }


def check_desktop(desktop, address, nonce, thread_id):
    result = subprocess.run(
        [str(desktop), "--server", address, "--check-native-projects",
         "--check-native-project-chat", thread_id],
        env={**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
        capture_output=True, text=True, timeout=12, check=False,
    )
    assert result.returncode == 0, "The native client could not load synthetic conversation history."
    assert result.stdout.splitlines() == ["Loaded persisted synthetic ACP thread history."]
    assert not result.stderr


def smoke(binary, desktop=None):
    project, first, second, missing = [str(uuid4()) for _ in range(4)]
    one, two = path(first), path(second)
    rows = [send(f"Generated first thread prompt {idx} café") for idx in range(1, PAGE_SIZE + 2)]
    other = send("Generated second thread prompt\n\n\t  indented café 🦀")
    all_first = [turn(idx, row) for idx, row in enumerate(rows, 1)]
    head = {"turns": all_first[-PAGE_SIZE:], "before": 2}
    tail = {"turns": all_first[:1], "before": None}
    head_second = {"turns": [turn(1, other)], "before": None}
    empty = {"turns": [], "before": None}

    with tempfile.TemporaryDirectory(prefix="t3-project-chat-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)

        with launch(binary, state, False) as (request, nonce, _):
            cookie = login(request, nonce, False)
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title="Generated project",
            ), cookie), 200)
            for thread_id in (first, second):
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread_id,
                    title="Generated thread",
                ), cookie), 200)
            expect(request("GET", one, headers=cookie), 404)
            expect(request("POST", one, rows[0], cookie), 404)

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("GET", one), 401)
            expect(request("POST", one, rows[0]), 401)
            cookie = login(request, nonce, True)
            for invalid in (
                {"Origin": None},
                {"Origin": "http://other.invalid"},
                {"Host": "other.invalid"},
            ):
                headers = {**cookie, **invalid}
                expect(request("GET", one, headers=headers), 403)
                expect(request("POST", one, rows[0], headers), 403)

            assert expect(request("GET", one, headers=cookie), 200) == empty
            assert expect(request("GET", two, headers=cookie), 200) == empty
            expect(request("GET", path(missing), headers=cookie), 404)
            expect(request("POST", path(missing), rows[0], cookie), 404)
            expect(request("POST", one, {**rows[0], "attachment": "not enabled"}, cookie), 400)

            for idx, (payload, expected) in enumerate(zip(rows, all_first), 1):
                assert expect(request("POST", one, payload, cookie), 200) == expected
                if idx == 1:
                    assert expect(request("POST", two, other, cookie), 200) == turn(1, other)
                    assert expect(request("POST", one, payload, cookie), 200) == expected
                    expect(request("POST", one, {**payload, "text": "Changed text"}, cookie), 409)

            assert expect(request("GET", one, headers=cookie), 200) == head
            assert expect(request("GET", f"{one}?before={head['before']}", headers=cookie), 200) == tail
            assert expect(request("GET", two, headers=cookie), 200) == head_second

            expect(request("POST", DISPATCH, command("thread.archive", threadId=first), cookie), 200)
            expect(request("POST", one, send("Must not be stored in archive"), cookie), 409)
            assert expect(request("GET", one, headers=cookie), 200) == head

        with launch(binary, state, False) as (request, nonce, _):
            cookie = login(request, nonce, False)
            expect(request("GET", one, headers=cookie), 404)
            expect(request("POST", two, send("Feature disabled"), cookie), 404)

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("GET", one, headers=cookie), 401)
            cookie = login(request, nonce, True)
            assert expect(request("GET", one, headers=cookie), 200) == head
            assert expect(request("GET", f"{one}?before={head['before']}", headers=cookie), 200) == tail
            assert expect(request("GET", two, headers=cookie), 200) == head_second
            assert expect(request("POST", two, other, cookie), 200) == turn(1, other)
            expect(request("POST", one, send("Still archived after restart"), cookie), 409)

        if desktop is not None:
            # The client consumes its own one-use bootstrap credential. The
            # server restarts with the same persisted disposable history.
            with launch(binary, state, True) as (_, nonce, address):
                check_desktop(desktop, address, nonce, second)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    smoke(args.server.resolve(), args.desktop.resolve() if args.desktop else None)
    print("Synthetic project chat verified on separate threads, with multiline text and tabs, paging and restart.")
    if args.desktop is not None:
        print("The headless native client loaded persisted synthetic project chat.")
