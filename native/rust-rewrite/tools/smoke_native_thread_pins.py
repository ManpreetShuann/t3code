"""Check explicit, durable native thread pins on generated metadata only."""

import argparse
from contextlib import closing
from datetime import datetime, timezone
import json
from pathlib import Path
import sqlite3
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import run
from smoke_local_workspace import clean_env
from smoke_native_projects import CATALOG, DISPATCH, command, expect, server, sign_in

PINS = f"{CATALOG}/thread-pins"
PIN = "thread.pin"
UNPIN = "thread.unpin"


def pins(request, cookie, sequence):
    reply = expect(request("GET", PINS, headers=cookie), 200)
    assert set(reply) == {"sequence", "pins"} and reply["sequence"] == sequence
    rows = reply["pins"]
    assert len({row["threadId"] for row in rows}) == len(rows)
    for row in rows:
        assert set(row) == {"threadId", "pinnedAt", "orderKey", "archived"}
        assert type(row["archived"]) is bool
        assert isinstance(row["pinnedAt"], str) and row["pinnedAt"].endswith("Z")
        assert datetime.fromisoformat(row["pinnedAt"]).tzinfo == timezone.utc
    return {row["threadId"]: row for row in rows}


def mutate(request, cookie, payload, sequence):
    assert expect(request("POST", PINS, payload, cookie), 200) == {"sequence": sequence}


def no_collateral_state(state):
    # This is the disposable test catalog alone, opened read-only. No Git
    # state, provider configuration, worktree, or real user history is used.
    uri = (state / "native-projects.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        assert db.execute("SELECT count(*) FROM chat_turns").fetchone() == (0,)
        assert db.execute("SELECT count(*) FROM native_project_workspaces").fetchone() == (0,)


def check(binary, desktop, root):
    state, disabled = root / "generated native catalog", root / "disabled fixture"
    for directory in (state, disabled):
        directory.mkdir(mode=0o700)
    project, first, second, unknown = (str(uuid4()) for _ in range(4))
    create = command("project.create", projectId=project, title="Generated pins project")
    pin_a = command(PIN, threadId=first, orderKey=" a001 ")
    pin_b = command(PIN, threadId=second)
    before_b = command(UNPIN, threadId=second)
    invalid_order = command(UNPIN, threadId=first, orderKey="a001")

    with server(binary, root, disabled, False) as (request, nonce, _):
        cookie = sign_in(request, nonce, False)
        expect(request("GET", PINS, headers=cookie), 404)
        expect(request("POST", PINS, pin_a, cookie), 404)

    with server(binary, root, state, True) as (request, nonce, address):
        expect(request("GET", PINS), 401)
        expect(request("POST", PINS, pin_a), 401)
        cookie = sign_in(request, nonce, True)
        for wrong in (
            {"Origin": None}, {"Origin": f"http://{address}/"},
            {"Origin": "http://other.invalid"}, {"Host": "other.invalid"},
        ):
            headers = {**cookie, **wrong}
            expect(request("GET", PINS, headers=headers), 403)
            expect(request("POST", PINS, pin_a, headers), 403)
        path_with_query = f"{PINS}?orderKey=a001"
        expect(request("GET", path_with_query, headers=cookie), 400)
        expect(request("POST", path_with_query, pin_a, cookie), 400)
        assert expect(request("HEAD", PINS, headers=cookie), 405) is None
        expect(request("PUT", PINS, pin_a, cookie), 405)

        expect(request("POST", DISPATCH, create, cookie), 200)
        for thread in (first, second):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title="Generated pinnable thread",
            ), cookie), 200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        assert catalog["sequence"] == 3 and pins(request, cookie, 3) == {}

        for bad in (
            {**pin_a, "orderKey": None}, {**pin_a, "orderKey": 1},
            {**pin_a, "orderKey": "é" * 65}, invalid_order,
            {**pin_a, "workspaceRoot": "generated-unrelated"},
            {**pin_a, "threadId": "not-a-uuid"}, {**pin_a, "commandId": "not-a-uuid"},
            b'{"type":"thread.pin","orderKey":',
            json.dumps(pin_a).encode()[:-1] + b',"orderKey":"duplicate"}',
        ):
            expect(request("POST", PINS, bad, cookie), 400)
        expect(request("POST", PINS, {**pin_a, "orderKey": "x" * 1030}, cookie), 413)
        expect(request("POST", PINS, {**pin_a, "threadId": unknown}, cookie), 404)
        expect(request("POST", PINS, {**pin_a, "commandId": create["commandId"]}, cookie), 409)
        assert pins(request, cookie, 3) == {}

        mutate(request, cookie, before_b, 4)
        mutate(request, cookie, pin_a, 5)
        first_pin = pins(request, cookie, 5)[first]
        assert not first_pin["archived"] and first_pin["orderKey"] == "a001"
        mutate(request, cookie, pin_a, 5)
        mutate(request, cookie, {**pin_a, "orderKey": "a001"}, 5)
        mutate(request, cookie, command(PIN, threadId=first, orderKey="a001"), 6)
        assert pins(request, cookie, 6) == {first: first_pin}
        for changed in (
            {**pin_a, "orderKey": "b002"}, {**pin_a, "threadId": second},
            {**before_b, "type": PIN},
        ):
            expect(request("POST", PINS, changed, cookie), 409)
        expect(request("POST", DISPATCH, {
            **create, "commandId": pin_a["commandId"], "type": "project.update",
        }, cookie), 409)

        mutate(request, cookie, pin_b, 7)
        both = pins(request, cookie, 7)
        assert both[first] == first_pin and both[second]["orderKey"] is None
        assert not both[second]["archived"]
        mutate(request, cookie, before_b, 4)
        assert pins(request, cookie, 7) == both
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 7}
        no_collateral_state(state)

        assert expect(request("POST", DISPATCH, command("thread.archive", threadId=first),
                      cookie), 200) == {"sequence": 8}
        dormant = {**both, first: {**first_pin, "archived": True}}
        assert pins(request, cookie, 8) == dormant
        mutate(request, cookie, pin_a, 5)
        for kind in (PIN, UNPIN):
            expect(request("POST", PINS, command(kind, threadId=first), cookie), 409)
        assert pins(request, cookie, 8) == dormant

    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert pins(request, cookie, 8) == dormant
        assert expect(request("POST", DISPATCH, command("thread.unarchive", threadId=first),
                      cookie), 200) == {"sequence": 9}
        assert pins(request, cookie, 9) == both
        drop = command(UNPIN, threadId=first)
        mutate(request, cookie, drop, 10)
        mutate(request, cookie, command(UNPIN, threadId=first), 11)
        mutate(request, cookie, drop, 10)
        mutate(request, cookie, pin_a, 5)
        assert pins(request, cookie, 11) == {second: both[second]}
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 11}

    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        mutate(request, cookie, before_b, 4)
        mutate(request, cookie, pin_b, 7)
        mutate(request, cookie, drop, 10)
        assert pins(request, cookie, 11) == {second: both[second]}
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 11}
        no_collateral_state(state)

    if desktop:
        with server(binary, root, state, True) as (_, nonce, address):
            rc, out, err = run([
                desktop, "--server", address, "--check-native-projects", "--check-native-thread-pins",
            ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(root)})
            assert (rc, out.splitlines(), err) == (0, ["Loaded saved thread pins."], "")
            assert not any(value in out for value in (project, first, second, nonce, "a001"))



def check_move(binary, root):
    state = root / "generated reorder catalog"
    state.mkdir(mode=0o700)
    project, other, one, two, three, sibling = (str(uuid4()) for _ in range(6))
    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        for pid in (project, other):
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=pid, title="Generated reorder group",
            ), cookie), 200)
        for tid, pid in ((one, project), (two, project), (three, project), (sibling, other)):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=pid, threadId=tid, title="Generated reorder item",
            ), cookie), 200)
        for sequence, tid in enumerate((one, two, three, sibling), start=7):
            mutate(request, cookie, command(PIN, threadId=tid), sequence)
        before = pins(request, cookie, 10)
        assert [tid for tid in before if tid != sibling] == [three, two, one]
        move = command("native.thread.pin.move", projectId=project, threadId=two,
                       neighborThreadId=three, expectedSequence=10)
        for changed in (
            {**move, "expectedSequence": 9},
            {**move, "neighborThreadId": sibling},
            {**move, "threadId": one},
        ):
            expect(request("POST", PINS, changed, cookie), 409)
            assert pins(request, cookie, 10) == before
        mutate(request, cookie, move, 11)
        after = pins(request, cookie, 11)
        assert [tid for tid in after if tid != sibling] == [two, three, one]
        assert after[sibling] == before[sibling]
        assert all(after[tid]["pinnedAt"] == before[tid]["pinnedAt"] for tid in before)
        mutate(request, cookie, move, 11)
        assert pins(request, cookie, 11) == after
        assert expect(request("POST", DISPATCH, command("thread.archive", threadId=three),
                      cookie), 200) == {"sequence": 12}
        expect(request("POST", PINS, command("native.thread.pin.move", projectId=project,
                       threadId=two, neighborThreadId=three, expectedSequence=12), cookie), 409)
    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        reopened = pins(request, cookie, 12)
        assert [tid for tid, pin in reopened.items() if tid != sibling and not pin["archived"]] == [two, one]
        assert reopened[three] == {**after[three], "archived": True}
        assert reopened[sibling] == before[sibling]
        no_collateral_state(state)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-thread-pins-smoke-") as temp:
        root = Path(temp).resolve()
        check(args.server.resolve(), args.desktop.resolve() if args.desktop else None, root)
        check_move(args.server.resolve(), root)
    print("Native thread pins verified for exact replay, dormant archive state and restart.")
