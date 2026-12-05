"""Exercise stoppable, incremental synthetic ACP in disposable project threads."""

import argparse
from pathlib import Path
import tempfile
import time
from uuid import uuid4

from smoke_native_project_chat import (
    CATALOG, DISPATCH, REPLY_PREFIX, command, expect, launch, login, path, send, turn,
)

PENDING = {"running", "stopping", "committing"}
TERMINAL = {"completed", "stopped", "failed"}
EMPTY = {"turns": [], "before": None}


def routes(thread_id, command_id):
    base = f"{CATALOG}/threads/{thread_id}/runs"
    status = f"{base}/{command_id}"
    return base, status, f"{status}/stop"


def snapshot(result):
    body = expect(result, 200)
    assert set(body) == {"phase", "text", "turn"}, "Unexpected run snapshot shape."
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


def smoke(binary):
    project, first, second, missing = [str(uuid4()) for _ in range(4)]
    interrupted = send("Disposable synthetic run to stop")
    committed = send("Disposable synthetic run to finish café")
    left, left_status, stop = routes(first, interrupted["commandId"])
    right, right_status, _ = routes(second, committed["commandId"])
    wrong, wrong_status, wrong_stop = routes(missing, interrupted["commandId"])
    _, cross_status, cross_stop = routes(second, interrupted["commandId"])
    expected = turn(1, committed)
    final = {"phase": "completed", "text": expected["reply"], "turn": expected}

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
            expect(request("POST", right, {**committed, "text": "Changed replay"}, cookie), 409)
            assert expect(request("GET", path(second), headers=cookie), 200) == {
                "turns": [expected], "before": None,
            }

        with launch(binary, state, True) as (request, nonce, _):
            expect(request("GET", right_status, headers=cookie), 401)
            cookie = login(request, nonce, True)
            assert expect(request("GET", path(first), headers=cookie), 200) == EMPTY
            assert expect(request("GET", path(second), headers=cookie), 200) == {
                "turns": [expected], "before": None,
            }
            assert snapshot(request("GET", right_status, headers=cookie)) == final
            assert snapshot(request("POST", right, committed, cookie)) == final


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    smoke(parser.parse_args().server.resolve())
    print("Synthetic project live runs verified: incremental reply, Stop, and durable completion.")
