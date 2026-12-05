"""Exercise disposable ACP profiles, text streaming, durable replay, and restart."""
import argparse
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time
import uuid

from websockets.sync.client import connect

from smoke_fixture_turn import control, no_frame, rpc

PATH = "/api/native-test/acp-turns"
SENTINEL = "should-not-return-an-unvalidated-private-value"
THREAD = {"threadId": "launch-check-thread", "requestCompletionMarker": True}


def wait_until(read, done, description, timeout=6):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        value = read()
        if done(value):
            return value
        time.sleep(0.015)
    raise AssertionError(f"Timed out waiting for {description}")


@contextmanager
def server(binary, root, enabled, writable):
    nonce = secrets.token_hex(32)
    args = [
        str(binary.resolve()), "--listen", "127.0.0.1:0",
        "--state-dir", str(root / "app-state"), "--test-thread-fixture",
    ]
    if writable:
        args.append("--test-turn-submit")
    with (root / "stderr").open("w+b") as stderr:
        child = subprocess.Popen(
            args, stderr=stderr, stdout=subprocess.DEVNULL,
            env={**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
                 "T3_NATIVE_TEST_ACP_CHAT": "1" if enabled else "0",
                 "TMPDIR": str(root)},
        )
        try:
            def startup():
                if child.poll() is not None:
                    raise AssertionError(f"Fixture server exited with status {child.returncode}")
                log = (root / "stderr").read_text(errors="replace")
                return re.search(r"Listening on http://(127\.0\.0\.1:\d+)\s", log)

            match = wait_until(startup, bool, "the fixture server to listen")
            yield match[1], nonce
        finally:
            if child.poll() is None:
                child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)


def client(address):
    def request(method, path=PATH, body=None, headers=None):
        conn = http.client.HTTPConnection(address, timeout=2)
        try:
            conn.request(
                method, path, json.dumps(body) if body is not None else None, headers or {},
            )
            response = conn.getresponse()
            payload = response.read(8193)
            assert len(payload) <= 8192
            assert response.getheader("Cache-Control") == "private, no-store"
            return response.status, response.headers, json.loads(payload) if payload else None
        finally:
            conn.close()
    return request


def login(request, nonce, origin):
    code, headers, session = request(
        "POST", "/api/auth/browser-session", {"credential": nonce},
        {"Content-Type": "application/json", "Origin": origin},
    )
    assert code == 200 and session["authenticated"]
    return {"Cookie": headers["set-cookie"].split(";")[0]}


def expect(request, status, *args, **kwargs):
    actual, _, payload = request(*args, **kwargs)
    assert actual == status, (args, actual, status, payload)
    return payload


def snapshot(value, turn_id, statuses):
    assert set(value) == {"id", "text", "status"}, value
    assert value["id"] == turn_id and value["status"] in statuses, value
    assert isinstance(value["text"], str) and len(value["text"]) <= 4096
    return value


def opt_in_and_auth(binary, scratch):
    for index, (enabled, writable) in enumerate([(False, True), (True, False), (True, True)]):
        root = scratch / str(index)
        root.mkdir()
        with server(binary, root, enabled, writable) as (address, nonce):
            request = client(address)
            origin = f"http://{address}"
            turn = {"id": "fixture-authorization", "text": "does this stream?"}
            cookie = login(request, nonce, origin)
            write = {**cookie, "Content-Type": "application/json", "Origin": origin}
            if not (enabled and writable):
                expect(request, 404, "GET", headers=cookie)
                expect(request, 404, "POST", body=turn, headers=write)
                continue
            expect(request, 401, "GET")
            expect(request, 401, "POST", body=turn, headers={**write, "Cookie": ""})
            expect(request, 403, "GET", headers={**cookie, "Host": "foreign.invalid"})
            expect(request, 403, "POST", body=turn, headers={**write, "Origin": "https://foreign.invalid"})
            expect(request, 403, "POST", body=turn, headers={**cookie, "Content-Type": "application/json"})
            assert expect(request, 200, "GET", headers=cookie) == {"enabled": True}

            # A caller cannot pass an executable, environment, or any other
            # input besides the turn ID, fixture profile/model, and inert text. Never echo a
            # rejected input in error payloads.
            error = expect(request, 400, "POST", body={**turn, "command": SENTINEL}, headers=write)
            assert SENTINEL not in json.dumps(error)
            for invalid in ("", " " * 20, "x" * 513):
                expect(request, 400, "POST", body={**turn, "text": invalid}, headers=write)
            expect(request, 413, "POST", body={**turn, "text": "x" * 8192}, headers=write)
            expect(request, 404, "GET", PATH + "/fixture-authorization", headers=cookie)
            expect(request, 404, "POST", PATH + "/fixture-authorization/cancel", headers=write)


def check_thread(request, address, cookie, turn_id, prompt, reply):
    ticket = expect(request, 200, "POST", "/api/auth/websocket-ticket/rpc", headers=cookie)
    url = f"ws://{address}/ws?orchestrationProtocol=2&wsTicket={ticket['ticket']}"
    with connect(url, origin=f"http://{address}", proxy=None, open_timeout=4, close_timeout=1) as socket:
        method = "orchestration.subscribeThread"
        initial = rpc(socket, method, THREAD, "acp-snapshot")
        assert initial["_tag"] == "Chunk"
        snapshot_frame, marker = initial["values"]
        assert snapshot_frame["kind"] == "snapshot" and snapshot_frame["snapshotSequence"] == 4
        assert marker == {"kind": "synchronized"}
        rows = [row["item"] for row in snapshot_frame["projection"]["visibleTurnItems"]]
        assert len(rows) == 4, "Only the seeds and the single completed ACP turn should persist"
        user, assistant = rows[-2:]
        assert user["messageId"] == f"acp-fixture-user:{turn_id}" and user["text"] == prompt
        assert assistant["messageId"] == f"fixture-reply:acp-fixture:{turn_id}"
        assert assistant["text"] == reply and assistant["streaming"] is False

        control(socket, "Interrupt", requestId="acp-snapshot", interruptors=[])
        interrupted = json.loads(socket.recv(timeout=4))
        assert interrupted["requestId"] == "acp-snapshot"
        assert interrupted["exit"]["cause"][0]["_tag"] == "Interrupt"

        replay = rpc(socket, method, {**THREAD, "afterSequence": 2}, "acp-resume")
        assert replay["_tag"] == "Chunk"
        user_event, assistant_event, marker = replay["values"]
        assert [user_event["kind"], assistant_event["kind"]] == ["event", "event"]
        assert [user_event["sequence"], assistant_event["sequence"]] == [3, 4]
        assert user_event["event"]["payload"] == user
        assert assistant_event["event"]["payload"] == assistant
        assert marker == {"kind": "synchronized"}
        control(socket, "Ack", requestId="acp-resume")
        no_frame(socket)


def stream_and_cancel(binary, scratch):
    root = scratch / "stream"
    root.mkdir()
    completed_id, prompt = "fixture-stream", "stream this synthetic text"
    cancelled_id = "fixture-cancel"
    with server(binary, root, True, True) as (address, nonce):
        first_nonce = nonce
        request = client(address)
        origin = f"http://{address}"
        cookie = login(request, nonce, origin)
        first_cookie = cookie
        write = {**cookie, "Content-Type": "application/json", "Origin": origin}

        def start(turn_id, text):
            value = expect(request, 202, "POST", body={"id": turn_id, "text": text}, headers=write)
            return snapshot(value, turn_id, {"running", "completed", "cancelled"})

        def read(turn_id):
            return snapshot(
                expect(request, 200, "GET", PATH + "/" + turn_id, headers=cookie),
                turn_id, {"running", "completed", "cancelled", "failed"},
            )

        turn_id, text = completed_id, prompt
        initial = start(turn_id, text)
        assert initial["status"] == "running"
        expect(request, 409, "POST", body={"id": "other-active-id", "text": text}, headers=write)
        partial = wait_until(
            lambda: read(turn_id), lambda item: item["status"] == "running" and bool(item["text"]),
            "partial assistant text before completion",
        )
        final = wait_until(
            lambda: read(turn_id), lambda item: item["status"] != "running", "turn completion",
        )
        assert final["status"] == "completed"
        assert final["text"] == f"ACP fixture: {text}"
        assert final["text"].startswith(partial["text"]) and len(final["text"]) > len(partial["text"])
        assert start(turn_id, text) == final and read(turn_id) == final
        error = expect(request, 409, "POST", body={"id": turn_id, "text": SENTINEL}, headers=write)
        assert SENTINEL not in json.dumps(error) and read(turn_id) == final
        completed = final

        turn_id = cancelled_id
        assert start(turn_id, "cancel this synthetic text")["status"] == "running"
        path = PATH + "/" + turn_id + "/cancel"
        expect(request, 403, "POST", path, headers={**cookie, "Origin": "https://foreign.invalid"})
        cancelled_partial = wait_until(
            lambda: read(turn_id), lambda item: item["status"] == "running" and bool(item["text"]),
            "transient partial assistant text before cancelling",
        )
        first = expect(request, 202, "POST", path, headers=write)
        snapshot(first, turn_id, {"running", "cancelled"})
        final = wait_until(
            lambda: read(turn_id), lambda item: item["status"] != "running", "confirmed cancellation",
        )
        assert final["status"] == "cancelled"
        assert final["text"].startswith(cancelled_partial["text"])
        assert expect(request, 202, "POST", path, headers=write) == final
        assert start(turn_id, "cancel this synthetic text") == final
        check_thread(request, address, cookie, completed_id, prompt, completed["text"])

    # The same fixture directory is reopened by a new server process and
    # authenticated with a new nonce; no in-memory ACP turn map survives.
    with server(binary, root, True, True) as (address, nonce):
        assert nonce != first_nonce
        request = client(address)
        origin = f"http://{address}"
        completed_path = PATH + "/" + completed_id
        expect(request, 401, "GET", completed_path, headers=first_cookie)
        cookie = login(request, nonce, origin)
        write = {**cookie, "Content-Type": "application/json", "Origin": origin}
        assert expect(request, 200, "GET", completed_path, headers=cookie) == completed
        assert expect(
            request, 202, "POST", body={"id": completed_id, "text": prompt}, headers=write,
        ) == completed
        conflict = expect(
            request, 409, "POST", body={"id": completed_id, "text": SENTINEL}, headers=write,
        )
        assert SENTINEL not in json.dumps(conflict)
        expect(request, 404, "GET", PATH + "/" + cancelled_id, headers=cookie)
        check_thread(request, address, cookie, completed_id, prompt, completed["text"])


def restore_profiles(binary, scratch):
    profiles = {
        "legacy-load": "ACP legacy load fixture: ",
        "current-resume": "ACP current resume fixture: ",
    }
    for profile, prefix in profiles.items():
        for model in ("alternate", "baseline"):
            check_restore_choice(binary, scratch, profiles, profile, prefix, model)


def check_restore_choice(binary, scratch, profiles, profile, prefix, model):
    root = scratch / f"{profile}-{model}"
    root.mkdir()
    id_prefix = "baseline--" if model == "baseline" else ""
    marker = "[Baseline] " if model == "baseline" else ""
    turn_id = f"{id_prefix}{profile}--{uuid.uuid4()}"
    turn_path = PATH + "/" + turn_id
    prompt = "continue after the synthetic ACP session is restored"
    body = {"id": turn_id, "text": prompt, "profile": profile}
    if model == "baseline":
        body["model"] = model
    wrong_model = "alternate" if model == "baseline" else "baseline"
    with server(binary, root, True, True) as (address, nonce):
        request = client(address)
        origin = f"http://{address}"
        cookie = login(request, nonce, origin)
        write = {**cookie, "Content-Type": "application/json", "Origin": origin}
        expect(request, 401, "POST", body=body, headers={**write, "Cookie": ""})
        other_profile = next(name for name in profiles if name != profile)
        for invalid in (
            {**body, "profile": SENTINEL},
            {**body, "profile": other_profile},
            {**body, "profile": "current-new"},
            {**body, "model": SENTINEL},
            {**body, "model": wrong_model},
            {**body, "id": str(uuid.uuid4())},
            {**body, "command": SENTINEL},
        ):
            failure = expect(request, 400, "POST", body=invalid, headers=write)
            assert SENTINEL not in json.dumps(failure)
        expect(request, 404, "GET", turn_path, headers=cookie)
        accepted = expect(request, 202, "POST", body=body, headers=write)
        snapshot(accepted, turn_id, {"running"})

        def read_turn():
            return snapshot(
                expect(request, 200, "GET", turn_path, headers=cookie),
                turn_id, {"running", "completed", "cancelled", "failed"},
            )

        final = wait_until(
            read_turn, lambda item: item["status"] != "running",
            f"{profile} fixture turn completion",
        )
        assert final == {"id": turn_id, "status": "completed", "text": prefix + marker + prompt}
        check_thread(request, address, cookie, turn_id, prompt, final["text"])

    # Reopen the same fixture DB: the exact same profile, model, and ID
    # must not run the peer again, duplicate it, or lose its reply.
    with server(binary, root, True, True) as (address, nonce):
        request = client(address)
        origin = f"http://{address}"
        cookie = login(request, nonce, origin)
        write = {**cookie, "Content-Type": "application/json", "Origin": origin}
        assert expect(request, 200, "GET", turn_path, headers=cookie) == final
        assert expect(request, 202, "POST", body=body, headers=write) == final
        expect(request, 400, "POST", body={**body, "model": wrong_model}, headers=write)
        error = expect(request, 409, "POST", body={**body, "text": SENTINEL}, headers=write)
        assert SENTINEL not in json.dumps(error)
        check_thread(request, address, cookie, turn_id, prompt, final["text"])


def smoke(binary):
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        opt_in_and_auth(binary, root)
        stream_and_cancel(binary, root)
        restore_profiles(binary, root)


def smoke_desktop(binary, desktop):
    with tempfile.TemporaryDirectory() as temporary:
        for enabled in (False, True):
            root = Path(temporary) / str(enabled)
            root.mkdir()
            with server(binary, root, enabled, True) as (address, nonce):
                output = subprocess.run(
                    [str(desktop.resolve()), "--server", address, "--check-test-acp-chat"],
                    env={**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
                    capture_output=True, text=True, timeout=15,
                )
                assert nonce not in output.stdout + output.stderr
                assert "t3_native_" not in output.stdout + output.stderr
                if enabled:
                    assert output.returncode == 0, output.stderr
                    assert output.stdout.strip() == "Synthetic ACP chat completed and confirmed stop."
                else:
                    assert output.returncode == 1 and not output.stdout
                    assert "did not enable synthetic ACP chat" in output.stderr


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    options = parser.parse_args()
    if options.desktop:
        smoke_desktop(options.server, options.desktop)
        print("Native client completed and stopped the ACP chat fixture; default disabled.")
    else:
        smoke(options.server)
        print("ACP fixture auth, streaming, cancellation, restore profiles, durable restart, and thread replay passed.")
