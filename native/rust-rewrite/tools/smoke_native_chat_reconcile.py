"""Prove completed native chat is keyed by thread and command, not prompt text."""

import argparse
from pathlib import Path
import tempfile
from uuid import uuid4

from smoke_native_project_chat import (
    DISPATCH, LOGIN, REPLY_PREFIX, command, expect, launch, login, path, send, turn,
)
from smoke_native_project_runs import routes, snapshot, wait


def smoke(server, state):
    project, target, sibling = (str(uuid4()) for _ in range(3))
    text = "Identical generated prompt café"
    prior, intended, unfinished = (send(text) for _ in range(3))
    target_runs, intended_status, _ = routes(target, intended["commandId"])
    _, sibling_status, _ = routes(sibling, intended["commandId"])
    _, unfinished_status, stop = routes(target, unfinished["commandId"])
    first = turn(1, prior)
    intended_turn = turn(2, intended)
    sibling_turn = turn(1, intended)

    def completed(row):
        return {"phase": "completed", "text": row["reply"], "turn": row}

    def history(*rows):
        return {"turns": list(rows), "before": None}

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Disposable reconciliation project",
        ), cookie), 200)
        for thread in (target, sibling):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread,
                title="Disposable reconciliation thread",
            ), cookie), 200)

        # Complete both plausible false positives. One shares the target and
        # prompt, the other shares the exact command and prompt, neither both.
        assert expect(request("POST", path(target), prior, cookie), 200) == first
        assert expect(request("POST", path(sibling), intended, cookie), 200) == sibling_turn
        assert expect(request("GET", path(target), headers=cookie), 200) == history(first)
        assert snapshot(request("GET", sibling_status, headers=cookie)) == completed(sibling_turn)
        expect(request("GET", intended_status, headers=cookie), 404)

        def status(route):
            return snapshot(request("GET", route, headers=cookie))

        assert snapshot(request("POST", target_runs, intended, cookie))["phase"] == "running"
        assert wait(lambda: status(intended_status), lambda run: run["phase"] == "completed") == (
            completed(intended_turn)
        )
        assert expect(request("GET", path(target), headers=cookie), 200) == history(
            first, intended_turn,
        )

        assert snapshot(request("POST", target_runs, unfinished, cookie))["phase"] == "running"
        wait(lambda: status(unfinished_status), lambda run: (
            run["phase"] == "running" and run["text"] == REPLY_PREFIX
        ))
        assert snapshot(request("POST", stop, headers=cookie))["phase"] in {"stopping", "stopped"}
        wait(lambda: status(unfinished_status), lambda run: run["phase"] == "stopped")
        assert expect(request("GET", path(target), headers=cookie), 200) == history(
            first, intended_turn,
        )

    with launch(server, state, True) as (request, nonce, _):
        def read_only(method, route, body=None, headers=None):
            assert method == "GET" or (method, route) == ("POST", LOGIN), (
                "The reopened listener must never receive a chat write."
            )
            return request(method, route, body, headers)

        cookie = login(read_only, nonce, True)
        for _ in range(2):
            assert snapshot(read_only("GET", intended_status, headers=cookie)) == completed(
                intended_turn,
            )
            assert snapshot(read_only("GET", sibling_status, headers=cookie)) == completed(
                sibling_turn,
            )
            assert expect(read_only("GET", path(target), headers=cookie), 200) == history(
                first, intended_turn,
            )
            assert expect(read_only("GET", path(sibling), headers=cookie), 200) == history(
                sibling_turn,
            )
            expect(read_only("GET", unfinished_status, headers=cookie), 404)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-chat-reconcile-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state)
    print("Native chat recovered exact completed commands, not same-text or sibling lookalikes.")
