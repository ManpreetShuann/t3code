"""Reopen completed synthetic project chat on a second Rust listener.

Only ordinary native metadata with --enable-synthetic-project-chat supports
this check. The generated and wire composer modes intentionally own ephemeral
state and reject --state-dir; this is not a restart check for those modes.
"""

import argparse
from pathlib import Path
import tempfile
from uuid import uuid4

from smoke_native_project_chat import (
    CATALOG, DISPATCH, LOGIN, REPLY_PREFIX, command, expect, launch, login, path, send,
)
from smoke_native_project_runs import EMPTY, routes, snapshot, wait


def smoke(binary):
    project, stopped_thread, completed_thread = (str(uuid4()) for _ in range(3))
    abandoned = send("Discard this generated reply")
    left_start, left_status, stop = routes(stopped_thread, abandoned["commandId"])
    committed = {
        **send("Restore this generated reply café 🦀\n\n  exactly as saved."),
        "profile": "legacy-load",
        "model": "baseline",
        "mode": "standard",
    }
    right_start, right_status, _ = routes(completed_thread, committed["commandId"])
    _, wrong_scope, _ = routes(stopped_thread, committed["commandId"])
    reply = "ACP legacy load fixture: [Baseline] " + committed["text"]
    turn = {"ordinal": 1, **committed, "reply": reply}
    final = {"phase": "completed", "text": reply, "turn": turn}
    history = {"turns": [turn], "before": None}

    with tempfile.TemporaryDirectory(prefix="t3-native-chat-reopen-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)

        with launch(binary, state, True) as (request, nonce, _):
            old_cookie = login(request, nonce, True)
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title="Disposable reopen project",
            ), old_cookie), 200)
            for thread_id in (stopped_thread, completed_thread):
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread_id,
                    title="Disposable reopen thread",
                ), old_cookie), 200)
                assert expect(request("GET", path(thread_id), headers=old_cookie), 200) == EMPTY
            catalog = expect(request("GET", CATALOG, headers=old_cookie), 200)

            def read(route):
                return snapshot(request("GET", route, headers=old_cookie))

            assert snapshot(request("POST", left_start, abandoned, old_cookie))["phase"] == "running"
            wait(
                lambda: read(left_status),
                lambda status: status["phase"] == "running" and status["text"] == REPLY_PREFIX,
            )
            stopped = snapshot(request("POST", stop, headers=old_cookie))
            assert stopped["phase"] in {"stopping", "stopped"}
            wait(lambda: read(left_status), lambda status: status["phase"] == "stopped")
            assert expect(request("GET", path(stopped_thread), headers=old_cookie), 200) == EMPTY

            assert snapshot(request("POST", right_start, committed, old_cookie))["phase"] == "running"
            assert wait(
                lambda: read(right_status), lambda status: status["phase"] == "completed",
            ) == final
            assert expect(request("GET", path(completed_thread), headers=old_cookie), 200) == history

        with launch(binary, state, True) as (request, nonce, _):
            def read_only(method, route, body=None, headers=None):
                assert method == "GET" or (method, route) == ("POST", LOGIN), (
                    "The reopened listener must never receive any dispatch."
                )
                return request(method, route, body, headers)

            expect(read_only("GET", right_status, headers=old_cookie), 401)
            cookie = login(read_only, nonce, True)
            assert cookie != old_cookie
            expect(read_only("GET", right_status, headers=old_cookie), 401)

            # Durable records are read before any command retry, which would
            # otherwise hide whether the fresh process recovered them.
            assert expect(read_only("GET", path(completed_thread), headers=cookie), 200) == history
            assert snapshot(read_only("GET", right_status, headers=cookie)) == final
            assert expect(read_only(
                "GET", f"{path(completed_thread)}?before=1", headers=cookie,
            ), 200) == EMPTY
            assert expect(read_only("GET", path(stopped_thread), headers=cookie), 200) == EMPTY
            expect(read_only("GET", left_status, headers=cookie), 404)
            expect(read_only("GET", wrong_scope, headers=cookie), 404)
            assert expect(read_only("GET", CATALOG, headers=cookie), 200) == catalog
            assert expect(read_only("GET", path(completed_thread), headers=cookie), 200) == history


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    args = parser.parse_args()
    smoke(args.server.resolve())
    print("Reopened completed synthetic chat and its exact receipt without redispatch; stopped run stayed absent.")
