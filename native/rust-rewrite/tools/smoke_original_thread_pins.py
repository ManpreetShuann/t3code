"""Exercise the original pin/unpin write lane with a disposable native catalog."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import run
from smoke_local_workspace import clean_env
from smoke_native_projects import DISPATCH, command, expect, sign_in
from smoke_native_thread_pins import PIN, UNPIN, mutate, no_collateral_state, pins
from smoke_original_thread_archive import ARCHIVE, ARCHIVE_FLAG, TITLE_FLAG, launch, receipt, typed_error
from smoke_original_thread_rename import (
    TAG, TICKETS, expect_policy_closed, expect_upgrade_denied, mint, open_socket, read_reply, write,
)

PIN_FLAG = "--enable-project-rpc-pin-compat"


def smoke(server, state, verify_original_schema):
    project, first, neighbor, missing = (str(uuid4()) for _ in range(4))
    pin = command(PIN, threadId=first, orderKey=" 010 ")
    unpin = command(UNPIN, threadId=first)
    unknown_pin = command(PIN, threadId=missing)
    unknown_unpin = command(UNPIN, threadId=missing)
    neighbor_pin = command(PIN, threadId=neighbor)

    with launch(server, state) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated original pins",
        ), cookie), 200)
        for thread in (first, neighbor):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title="Generated thread",
            ), cookie), 200)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, pin)
        assert pins(request, cookie, 3) == {}

    with launch(server, state, TITLE_FLAG, ARCHIVE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, pin)
        assert pins(request, cookie, 3) == {}

    env = {**clean_env(), "TMPDIR": str(state.parent)}
    for args in (
        [PIN_FLAG],
        ["--native-project-metadata", "--state-dir", state, PIN_FLAG, "--enable-synthetic-project-chat"],
    ):
        rc, out, err = run([server, *args], env)
        assert rc != 0 and not out and "Listening on" not in err and str(state) not in err

    with launch(server, state, PIN_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        expect(request("POST", TICKETS), 401)
        expect(request("POST", TICKETS, headers={**cookie, "Origin": "http://outside.invalid"}), 403)
        ticket = mint(request, cookie, origin)
        expect_upgrade_denied(ticket, "http://outside.invalid", 403)
        expect_upgrade_denied(ticket.split("&wsTicket=", 1)[0], origin, 401, additional_headers=cookie)
        with open_socket(ticket, origin) as socket:
            pin_error = typed_error(write(socket, unknown_pin, "missing-pin"), unknown_pin)
            unpin_error = typed_error(write(socket, unknown_unpin, "missing-unpin"), unknown_unpin)
            for i, invalid in enumerate((
                {**pin, "orderKey": None}, {**pin, "orderKey": " "}, {**pin, "orderKey": "é" * 65},
                {**pin, "threadId": "not-native"}, {**pin, "projectId": project},
                {**unpin, "orderKey": "010"},
            )):
                typed_error(write(socket, invalid, f"invalid-{i}"), invalid)
            envelope = json.dumps({
                "_tag": "Request", "id": "duplicate-order", "tag": TAG, "headers": [],
            })
            payload = json.dumps(pin)[:-1] + ',"orderKey":"duplicate"}'
            socket.send(envelope[:-1] + ',"payload":' + payload + "}")
            typed_error(read_reply(socket, "duplicate-order"), pin)
            assert pins(request, cookie, 3) == {}

            assert write(socket, pin, "original-pin") == receipt(4)
            mutate(request, cookie, {**pin, "orderKey": "010"}, 4)
            initial = pins(request, cookie, 4)
            assert set(initial) == {first} and initial[first]["orderKey"] == "010"
            change = {**pin, "threadId": neighbor}
            typed_error(write(socket, change, "changed-replay"), change)
            assert pins(request, cookie, 4) == initial
            mutate(request, cookie, neighbor_pin, 5)
            assert write(socket, neighbor_pin, "native-first") == receipt(5)
            assert set(pins(request, cookie, 5)) == {first, neighbor}
        expect_upgrade_denied(ticket, origin, 401)
        for denied in (command(ARCHIVE, threadId=first), command("thread.delete", threadId=first)):
            with open_socket(mint(request, cookie, origin), origin) as socket:
                expect_policy_closed(socket, denied)

    with launch(server, state, PIN_FLAG, ARCHIVE_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, pin, "pin-restart") == receipt(4)
            mutate(request, cookie, unpin, 6)
            assert write(socket, unpin, "unpin-retry") == receipt(6)
            assert write(socket, pin, "old-pin-after-unpin") == receipt(4)
            assert set(pins(request, cookie, 6)) == {neighbor}
            archive = command(ARCHIVE, threadId=neighbor)
            assert write(socket, archive, "archive") == receipt(7)
            conflict = command(UNPIN, threadId=neighbor)
            typed_error(write(socket, conflict, "archived-pin-retained"), conflict)
            assert pins(request, cookie, 7)[neighbor]["archived"]

    with launch(server, state, PIN_FLAG) as (request, nonce, origin):
        cookie = sign_in(request, nonce, True)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            assert write(socket, unpin, "unpin-restart") == receipt(6)
        assert set(pins(request, cookie, 7)) == {neighbor}
        assert pins(request, cookie, 7)[neighbor]["archived"]
    no_collateral_state(state)

    if verify_original_schema:
        checker = Path(__file__).with_name("verify-turn-schema.mjs")
        for payload, sequence, error in ((pin, 4, pin_error), (unpin, 6, unpin_error)):
            subprocess.run(
                ["node", str(checker)], text=True, check=True, timeout=15,
                input=json.dumps({"input": payload, "output": {"sequence": sequence},
                                  "error": error, "events": []}),
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-pin-rpc-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.verify_original_schema)
    print("Original pin and unpin verified over one-use tickets and shared native receipts.")
