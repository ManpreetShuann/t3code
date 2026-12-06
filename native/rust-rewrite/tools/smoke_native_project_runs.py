"""Exercise stoppable, incremental synthetic ACP in disposable project threads."""

import argparse
from pathlib import Path
import subprocess
import tempfile
import time
from uuid import uuid4

from smoke_local_workspace import clean_env
from smoke_native_project_chat import (
    CATALOG, DISPATCH, REPLY_PREFIX, command, expect, launch, login, path, send, turn,
)
from smoke_native_project_permission import smoke as smoke_permission

PENDING = {"running", "stopping", "committing"}
TERMINAL = {"completed", "stopped", "failed"}
EMPTY = {"turns": [], "before": None}
DESKTOP_OK = "Native synthetic project streaming and Stop verified."
FIXTURE_PLAN = {
    "revision": 1,
    "steps": [
        {"text": "Review the preview request", "status": "completed"},
        {"text": "Prepare the preview reply", "status": "running"},
        {"text": "Finish the preview run", "status": "pending"},
    ],
}


def routes(thread_id, command_id):
    base = f"{CATALOG}/threads/{thread_id}/runs"
    status = f"{base}/{command_id}"
    return base, status, f"{status}/stop"


def snapshot(result, *, plan_enabled=False):
    body = expect(result, 200)
    fields = {"phase", "text", "turn"}
    if "plan" in body:
        assert plan_enabled and body["phase"] == "running", "Unexpected plan visibility."
        assert body["plan"] == FIXTURE_PLAN, "Unexpected plan field or ordered steps."
        assert type(body["plan"]["revision"]) is int
        assert all(step["text"] not in body["text"] for step in FIXTURE_PLAN["steps"])
        fields.add("plan")
    assert set(body) == fields, "Unexpected run snapshot shape."
    assert body["phase"] in PENDING | TERMINAL, "Unrecognized run phase."
    assert isinstance(body["text"], str)
    if body["phase"] != "completed":
        assert body["turn"] is None, "Uncompleted run exposed a committed turn."
    return body


def wait(read, condition):
    deadline = time.monotonic() + 6
    while time.monotonic() < deadline:
        status = read()
        if condition(status):
            return status
        assert status["phase"] not in TERMINAL, "Run finished before the required state."
        time.sleep(0.005)
    raise AssertionError("Timed out polling the synthetic ACP run.")


def check_desktop(desktop, address, nonce):
    return subprocess.run(
        [str(desktop), "--server", address, "--check-native-project-run"],
        env={**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
        capture_output=True, text=True, timeout=20, check=False,
    )


def smoke_plan(binary):
    """A generated ACP task plan is live-only, scoped, and separate from text."""
    project, first, second, missing = [str(uuid4()) for _ in range(4)]
    interrupted = send("Disposable current fixture plan")
    committed = {**send("Disposable legacy fixture plan"), "profile": "legacy-load",
                 "model": "baseline", "mode": "standard"}
    left, left_status, left_stop = routes(first, interrupted["commandId"])
    right, right_status, right_stop = routes(second, committed["commandId"])
    _, cross_status, cross_stop = routes(first, committed["commandId"])
    wrong, wrong_status, _ = routes(missing, committed["commandId"])
    plan = "?plan=fixture"
    reply = "ACP legacy load fixture: [Baseline] " + committed["text"]
    saved = {"ordinal": 1, **committed, "reply": reply}
    final = {"phase": "completed", "text": reply, "turn": saved}
    history = {"turns": [saved], "before": None}

    with tempfile.TemporaryDirectory(prefix="t3-project-plan-smoke-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        with launch(binary, state, False) as (request, nonce, _):
            cookie = login(request, nonce, False)
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title="Generated plan project",
            ), cookie), 200)
            for thread_id in (first, second):
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread_id,
                    title="Generated plan thread",
                ), cookie), 200)
            expect(request("POST", left + plan, interrupted, cookie), 404)

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("POST", left + plan, interrupted), 401)
            expect(request("GET", left_status), 401)
            cookie = login(request, nonce, True)
            for invalid in ({"Origin": None}, {"Origin": "http://other.invalid"},
                            {"Host": "other.invalid"}):
                headers = {**cookie, **invalid}
                expect(request("POST", left + plan, interrupted, headers), 403)
                expect(request("GET", left_status, headers=headers), 403)
            expect(request("POST", left + plan + "&permission=fixture", interrupted, cookie), 400)
            expect(request("POST", left + "?plan=unknown", interrupted, cookie), 400)
            expect(request("POST", wrong + plan, committed, cookie), 404)
            expect(request("GET", wrong_status, headers=cookie), 404)

            def observe_plan(start, status, payload, prefix):
                initial = snapshot(request("POST", start + plan, payload, cookie))
                assert initial["phase"] == "running"

                def read():
                    return snapshot(request("GET", status, headers=cookie), plan_enabled=True)

                def visible(body):
                    return "plan" in body and body["text"].startswith(prefix)

                wait(read, visible)
                assert snapshot(request("POST", start + plan, payload, cookie))["phase"] == "running"
                expect(request("POST", start, payload, cookie), 409)
                return read

            read = observe_plan(left, left_status, interrupted, REPLY_PREFIX)
            expect(request("GET", left_status), 401)
            # A scoped denial uses a different thread and an unchanged command.
            _, other_status, other_stop = routes(second, interrupted["commandId"])
            expect(request("GET", other_status, headers=cookie), 404)
            expect(request("POST", other_stop, headers=cookie), 404)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY
            stopping = snapshot(request("POST", left_stop, headers=cookie))
            assert stopping["phase"] in {"stopping", "stopped"}
            stopped = wait(read, lambda body: body["phase"] == "stopped")
            assert "plan" not in stopped and stopped == snapshot(
                request("POST", left + plan, interrupted, cookie)
            )
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY

            read = observe_plan(right, right_status, committed, "ACP legacy load fixture: [Baseline] ")
            expect(request("GET", cross_status, headers=cookie), 404)
            expect(request("POST", cross_stop, headers=cookie), 404)
            assert wait(read, lambda body: body["phase"] == "completed") == final
            assert snapshot(request("POST", right + plan, committed, cookie)) == final
            assert snapshot(request("POST", right, committed, cookie)) == final
            assert snapshot(request("POST", right_stop, headers=cookie)) == final
            assert expect(request("GET", path(second), headers=cookie), 200) == history

        with launch(binary, state, True) as (request, nonce, _):
            cookie = login(request, nonce, True)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY
            assert expect(request("GET", path(second), headers=cookie), 200) == history
            # Start with opt-in before status can materialize a reconstructed entry.
            assert snapshot(request("POST", right + plan, committed, cookie)) == final
            assert snapshot(request("POST", right + plan, committed, cookie)) == final
            assert snapshot(request("GET", right_status, headers=cookie)) == final
            assert expect(request("GET", path(second), headers=cookie), 200) == history


def smoke(binary, desktop=None):
    project, first, second, missing = [str(uuid4()) for _ in range(4)]
    interrupted = send("Disposable synthetic run to stop")
    committed = send("Disposable synthetic run to finish café")
    left, left_status, stop = routes(first, interrupted["commandId"])
    right, right_status, _ = routes(second, committed["commandId"])
    wrong, wrong_status, wrong_stop = routes(missing, interrupted["commandId"])
    _, cross_status, cross_stop = routes(second, interrupted["commandId"])
    expected = turn(1, committed)
    final = {"phase": "completed", "text": expected["reply"], "turn": expected}
    legacy = {
        **send("Generated ACP version one conversation"),
        "profile": "legacy-load",
        "model": "baseline",
        "mode": "standard",
    }
    resumed = {
        **send("Generated ACP version two conversation"),
        "profile": "current-resume",
        "mode": "standard",
    }
    option_cases = [
        (legacy, "ACP legacy load fixture: [Baseline] ", 2),
        (resumed, "ACP current resume fixture: ", 3),
    ]
    selected = []
    for payload, prefix, ordinal in option_cases:
        _, status, _ = routes(second, payload["commandId"])
        reply = prefix + payload["text"]
        result = {"phase": "completed", "text": reply,
                  "turn": {"ordinal": ordinal, **payload, "reply": reply}}
        selected.append((payload, status, result))
    history = {"turns": [expected] + [entry[2]["turn"] for entry in selected], "before": None}

    with tempfile.TemporaryDirectory(prefix="t3-project-runs-smoke-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        with launch(binary, state, False) as (request, nonce, _):
            cookie = login(request, nonce, False)
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title="Generated project",
            ), cookie), 200)
            for thread_id in (first, second):
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread_id, title="Generated thread",
                ), cookie), 200)
            expect(request("POST", left, interrupted, cookie), 404)
            expect(request("GET", left_status, headers=cookie), 404)
            expect(request("POST", stop, headers=cookie), 404)

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("POST", left, interrupted), 401)
            expect(request("GET", left_status), 401)
            expect(request("POST", stop), 401)
            cookie = login(request, nonce, True)
            for wrong_headers in ({"Origin": None}, {"Origin": "http://other.invalid"},
                                  {"Host": "other.invalid"}):
                headers = {**cookie, **wrong_headers}
                expect(request("POST", left, interrupted, headers), 403)
                expect(request("GET", left_status, headers=headers), 403)
                expect(request("POST", stop, headers=headers), 403)
            expect(request("POST", wrong, interrupted, cookie), 404)
            expect(request("GET", wrong_status, headers=cookie), 404)
            expect(request("POST", wrong_stop, headers=cookie), 404)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY

            initial = snapshot(request("POST", left, interrupted, cookie))

            def read_left():
                return snapshot(request("GET", left_status, headers=cookie))

            def has_prefix(status):
                return status["phase"] == "running" and status["text"] == REPLY_PREFIX

            if not has_prefix(initial):
                wait(read_left, has_prefix)
            stopping = snapshot(request("POST", stop, headers=cookie))
            assert stopping["phase"] in {"stopping", "stopped"}
            stopped = wait(read_left, lambda status: status["phase"] == "stopped")
            assert read_left() == stopped
            assert snapshot(request("POST", stop, headers=cookie)) == stopped
            assert snapshot(request("POST", left, interrupted, cookie)) == stopped
            expect(request("POST", path(first), interrupted, cookie), 409)
            expect(request("GET", cross_status, headers=cookie), 404)
            expect(request("POST", cross_stop, headers=cookie), 404)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY

            snapshot(request("POST", right, committed, cookie))
            complete = wait(
                lambda: snapshot(request("GET", right_status, headers=cookie)),
                lambda status: status["phase"] == "completed",
            )
            assert complete == final
            assert snapshot(request("POST", right, committed, cookie)) == final
            assert snapshot(request("POST", right, {**committed, "mode": "selected"}, cookie)) == final
            expect(request("POST", right, {**committed, "text": "Changed replay"}, cookie), 409)
            expect(request("POST", right, {**committed, "mode": "standard"}, cookie), 409)
            assert expect(request("GET", path(second), headers=cookie), 200) == {
                "turns": [expected], "before": None,
            }
            for invalid in (
                {**send("Invalid fixture profile"), "profile": "unknown"},
                {**send("Invalid fixture model"), "model": "unknown"},
                {**send("Invalid fixture mode"), "mode": "unknown"},
            ):
                expect(request("POST", right, invalid, cookie), 400)
                expect(request("POST", path(second), invalid, cookie), 400)
            blocked = {**send("Generated mode must not arm permission"), "mode": "standard"}
            expect(request("POST", right + "?permission=fixture", blocked, cookie), 400)
            for payload, status, result in selected:
                snapshot(request("POST", right, payload, cookie))
                expect(request("POST", right, {**payload, "mode": "selected"}, cookie), 409)
                complete = wait(
                    lambda: snapshot(request("GET", status, headers=cookie)),
                    lambda status: status["phase"] == "completed",
                )
                assert complete == result
                assert snapshot(request("POST", right, payload, cookie)) == result
                expect(request("POST", right, {**payload, "profile": "current-new"}, cookie), 409)
                other_model = "alternate" if payload.get("model") == "baseline" else "baseline"
                expect(request("POST", right, {**payload, "model": other_model}, cookie), 409)
            assert expect(request("GET", path(second), headers=cookie), 200) == history

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("GET", right_status, headers=cookie), 401)
            cookie = login(request, nonce, True)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY
            assert expect(request("GET", path(second), headers=cookie), 200) == history
            assert snapshot(request("GET", right_status, headers=cookie)) == final
            assert snapshot(request("POST", right, committed, cookie)) == final
            for payload, status, result in selected:
                assert snapshot(request("GET", status, headers=cookie)) == result
                assert snapshot(request("POST", right, payload, cookie)) == result
                assert expect(request("POST", path(second), payload, cookie), 200) == result["turn"]
                expect(request("POST", path(second), {**payload, "mode": "selected"}, cookie), 409)
                expect(request("POST", path(second), {**payload, "profile": "current-new"}, cookie),
                       409)
                other_model = "alternate" if payload.get("model") == "baseline" else "baseline"
                expect(request("POST", path(second), {**payload, "model": other_model}, cookie),
                       409)
            assert expect(request("GET", path(second), headers=cookie), 200) == history
            catalog_before = expect(request("GET", CATALOG, headers=cookie), 200)

        if desktop is not None:
            fresh = state.parent / "native-check"
            fresh.mkdir(mode=0o700)
            with launch(binary, fresh, True) as (_, nonce, address):
                result = check_desktop(desktop, address, nonce)
                assert result.returncode == 0, "Native synthetic streaming and Stop check failed."
                assert result.stdout.splitlines() == [DESKTOP_OK] and not result.stderr

            # Do not let a diagnostic mutate an existing project catalog.
            # The process may consume the nonce while checking emptiness,
            # so inspect the catalog with a fresh server lease afterward.
            with launch(binary, state, True) as (_, nonce, address):
                result = check_desktop(desktop, address, nonce)
                assert result.returncode != 0 and not result.stdout, (
                    "Native check unexpectedly accepted a populated generated catalog."
                )
                assert result.stderr and all(value not in result.stderr for value in (
                    nonce, str(state), project, first, second, committed["text"],
                )), "Native refusal exposed generated catalog details."
            with launch(binary, state, True) as (request, nonce, _):
                cookie = login(request, nonce, True)
                assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog_before
                assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY
                assert expect(request("GET", path(second), headers=cookie), 200) == history


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    smoke(args.server.resolve(), args.desktop.resolve() if args.desktop else None)
    print("Synthetic project runs verified: incremental reply, Stop, and durable ACP options.")
    smoke_plan(args.server.resolve())
    print("Synthetic ACP plan verified: gated live tasks, Stop, history isolation and durable replay.")
    smoke_permission(args.server.resolve())
    print("Synthetic ACP permission verified: allow once, denial, Stop, lease and restart.")
    if args.desktop is not None:
        print("Headless native synthetic run check verified fresh-state use and refused existing data.")
