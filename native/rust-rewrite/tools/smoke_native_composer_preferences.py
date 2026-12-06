"""Verify durable per-thread synthetic ACP composer preferences over loopback."""

import argparse
from contextlib import closing
import http.client
from pathlib import Path
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import clean_env
from smoke_native_project_chat import CATALOG, DISPATCH, command, expect, launch, login, path, send
from smoke_native_project_runs import routes, snapshot, wait

DEFAULT = {"profile": "current-new", "model": "alternate"}
LEGACY = {"profile": "legacy-load", "model": "baseline", "mode": "standard"}
RESUME = {"profile": "current-resume", "model": "alternate"}
DESKTOP_OK = "Loaded saved Preview composer preferences."


def preferences(thread):
    return f"{CATALOG}/threads/{thread}/composer-preferences"


def read(request, route, cookie, expected):
    assert expect(request("GET", route, headers=cookie), 200) == expected


def put(request, route, cookie, value):
    assert expect(request("PUT", route, value, cookie), 204) is None


def raw_rejected(address, route, cookie, body):
    # The shared JSON client canonicalizes dictionaries. Send raw bytes here
    # to exercise duplicate-key and malformed-body rejection at real HTTP.
    with closing(http.client.HTTPConnection(address, timeout=4)) as connection:
        connection.request("PUT", route, body, {
            **cookie, "Origin": f"http://{address}", "Content-Type": "application/json",
        })
        response = connection.getresponse()
        wire = response.read(8193)
        assert response.status == 400
        assert len(wire) <= 8192 and b"generated-parser-rejection" not in wire
        assert response.getheader("Cache-Control") == "private, no-store"


def check_desktop(server, desktop, state, thread):
    with launch(server, state, True) as (_, nonce, address):
        result, out, err = run([
            desktop, "--server", address, "--check-native-projects",
            "--check-native-project-composer-preferences", thread,
        ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)})
        assert result == 0 and out.splitlines() == [DESKTOP_OK] and not err
        assert not SECRET_SHAPE.search(out) and thread not in out and str(state) not in out


def smoke(server, state, desktop=None):
    project, first, second, missing = (str(uuid4()) for _ in range(4))
    left, right = preferences(first), preferences(second)
    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated composer preference project",
        ), cookie), 200)
        for thread in (first, second):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title="Generated preference thread",
            ), cookie), 200)
        expect(request("GET", left, headers=cookie), 404)
        expect(request("PUT", left, LEGACY, cookie), 404)

    with launch(server, state, True) as (request, nonce, address):
        expect(request("GET", left), 401)
        expect(request("PUT", left, LEGACY), 401)
        cookie = login(request, nonce, True)
        for wrong in (
            {"Origin": None}, {"Origin": "http://outside.invalid"},
            {"Origin": f"http://{address}/"}, {"Host": "outside.invalid"},
        ):
            headers = {**cookie, **wrong}
            expect(request("GET", left, headers=headers), 403)
            expect(request("PUT", left, LEGACY, headers), 403)
        for route, status in (
            (preferences(missing), 404), (preferences("not-a-native-uuid"), 400),
            (f"{left}?model=alternate", 400),
        ):
            expect(request("GET", route, headers=cookie), status)
            expect(request("PUT", route, LEGACY, cookie), status)
        assert expect(request("HEAD", left, headers=cookie), 405) is None
        expect(request("POST", left, LEGACY, cookie), 405)
        read(request, left, cookie, DEFAULT)
        read(request, right, cookie, DEFAULT)
        put(request, right, cookie, {**DEFAULT, "mode": "selected"})
        read(request, right, cookie, DEFAULT)  # Default remains omitted on the wire.
        expect(request("POST", path(first), send("Generated transcript before preferences"), cookie),
               200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        prior_history = expect(request("GET", path(first), headers=cookie), 200)
        other_history = expect(request("GET", path(second), headers=cookie), 200)
        assert catalog["sequence"] == 3 and len(prior_history["turns"]) == 1

        for value in (
            {}, {"model": "baseline"}, {"profile": "legacy-load"},
            {**LEGACY, "profile": None}, {**LEGACY, "model": "Baseline"},
            {**LEGACY, "profile": "unlisted-generated"},
            {**LEGACY, "mode": "unknown"}, {**LEGACY, "mode": None},
            {**LEGACY, "permission": "fixture"}, {**LEGACY, "prompt": "generated-parser-rejection"},
        ):
            expect(request("PUT", left, value, cookie), 400)
        for body in (
            b'{"profile":"legacy-load","model":',
            b'{"profile":"legacy-load","profile":"current-resume","model":"baseline"}',
            b'{"profile":"legacy-load","model":"baseline","model":"alternate"}',
            b'{"profile":"legacy-load","model":"baseline","mode":"selected","mode":"standard"}',
        ):
            raw_rejected(address, left, cookie, body)
        expect(request("PUT", left, {**LEGACY, "model": "x" * 130}, cookie), 413)
        read(request, left, cookie, DEFAULT)

        put(request, left, cookie, LEGACY)
        put(request, right, cookie, RESUME)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog
        assert expect(request("GET", path(first), headers=cookie), 200) == prior_history
        read(request, left, cookie, LEGACY)
        read(request, right, cookie, RESUME)

        # A generated run owns the linked thread's writer lane. An attempted
        # concurrent preference edit must not become durable later.
        pending = send("Generated stoppable composer preference fixture")
        start, status, stop = routes(second, pending["commandId"])
        snapshot(request("POST", start, pending, cookie))
        expect(request("PUT", right, DEFAULT, cookie), 503)
        snapshot(request("POST", stop, headers=cookie))
        wait(lambda: snapshot(request("GET", status, headers=cookie)),
             lambda row: row["phase"] == "stopped")
        read(request, right, cookie, RESUME)
        assert expect(request("GET", path(second), headers=cookie), 200) == other_history

    if desktop is not None:
        check_desktop(server, desktop, state, first)
        check_desktop(server, desktop, state, second)

    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        expect(request("GET", left, headers=cookie), 404)
        expect(request("PUT", left, RESUME, cookie), 404)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        read(request, left, cookie, LEGACY)
        read(request, right, cookie, RESUME)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog
        assert expect(request("POST", DISPATCH, command("thread.archive", threadId=first),
                      cookie), 200) == {"sequence": 4}
        read(request, left, cookie, LEGACY)
        expect(request("PUT", left, DEFAULT, cookie), 409)
        read(request, left, cookie, LEGACY)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        read(request, left, cookie, LEGACY)
        expect(request("PUT", left, RESUME, cookie), 409)
        assert expect(request("POST", DISPATCH, command("thread.unarchive", threadId=first),
                      cookie), 200) == {"sequence": 5}
        read(request, left, cookie, LEGACY)
        read(request, right, cookie, RESUME)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 5}
        assert expect(request("GET", path(first), headers=cookie), 200) == prior_history
        assert expect(request("GET", path(second), headers=cookie), 200) == other_history
        # The write lane is available initially and after a restore/stop.
        put(request, left, cookie, DEFAULT)
        read(request, left, cookie, DEFAULT)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 5}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-composer-preferences-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.desktop.resolve() if args.desktop else None)
    print("Native composer selections and mode verified across thread isolation, stop, archive and restart.")
