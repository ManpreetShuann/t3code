"""Exercise the disposable ACP text-stream API over authenticated loopback HTTP."""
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

PATH = "/api/native-test/acp-turns"
SENTINEL = "should-not-return-an-unvalidated-private-value"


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
            # input besides the turn ID and the inert text. Never echo a
            # rejected input in error payloads.
            error = expect(request, 400, "POST", body={**turn, "command": SENTINEL}, headers=write)
            assert SENTINEL not in json.dumps(error)
            for invalid in ("", " " * 20, "x" * 513):
                expect(request, 400, "POST", body={**turn, "text": invalid}, headers=write)
            expect(request, 413, "POST", body={**turn, "text": "x" * 8192}, headers=write)
            expect(request, 404, "GET", PATH + "/fixture-authorization", headers=cookie)
            expect(request, 404, "POST", PATH + "/fixture-authorization/cancel", headers=write)


def stream_and_cancel(binary, scratch):
    root = scratch / "stream"
    root.mkdir()
    with server(binary, root, True, True) as (address, nonce):
        request = client(address)
        origin = f"http://{address}"
        cookie = login(request, nonce, origin)
        write = {**cookie, "Content-Type": "application/json", "Origin": origin}

        def start(turn_id, text):
            value = expect(request, 202, "POST", body={"id": turn_id, "text": text}, headers=write)
            return snapshot(value, turn_id, {"running", "completed", "cancelled"})

        def read(turn_id):
            return snapshot(
                expect(request, 200, "GET", PATH + "/" + turn_id, headers=cookie),
                turn_id, {"running", "completed", "cancelled", "failed"},
            )

        turn_id = "fixture-stream"
        text = "stream this synthetic text"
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

        turn_id = "fixture-cancel"
        assert start(turn_id, "cancel this synthetic text")["status"] == "running"
        path = PATH + "/" + turn_id + "/cancel"
        expect(request, 403, "POST", path, headers={**cookie, "Origin": "https://foreign.invalid"})
        first = expect(request, 202, "POST", path, headers=write)
        snapshot(first, turn_id, {"running", "cancelled"})
        final = wait_until(
            lambda: read(turn_id), lambda item: item["status"] != "running", "confirmed cancellation",
        )
        assert final["status"] == "cancelled"
        assert expect(request, 202, "POST", path, headers=write) == final
        assert start(turn_id, "cancel this synthetic text") == final


def smoke(binary):
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        opt_in_and_auth(binary, root)
        stream_and_cancel(binary, root)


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
        print("ACP fixture auth, partial text, completion, cancellation and idempotency passed.")
