"""Verify real title edits, receipts, and historical shell deltas on loopback."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from uuid import uuid4

from smoke_original_event_shell import CODEC, launch, read_shell
from smoke_original_event_shell_stream import MARKER, assert_delta, cancel, chunk, control, no_frame, subscribe
from smoke_original_thread_archive import typed_error
from smoke_original_thread_create import EMPTY_COLLECTIONS, PINNED, PROJECTION, create, sign_in
from smoke_original_thread_rename import call, expect_policy_closed, mint, open_socket, write

TITLE = "thread.metadata.update"
CHECK = CODEC.split("exact(OrchestrationV2ShellHttpSnapshot, wire.before);", 1)[0] + """
for (const shell of wire.shells) exact(OrchestrationV2ShellHttpSnapshot, shell);
for (const row of wire.accepted) {
  exact(schemas.dispatchCommand.input, row.command);
  exact(schemas.dispatchCommand.output, row.ack);
}
for (const row of wire.denied) {
  exact(schemas.dispatchCommand.input, row.command);
  exact(OrchestrationV2DispatchCommandError, row.error);
}
exact(schemas.getThreadProjection.input, wire.detailRequest);
exact(schemas.getThreadProjection.output, wire.detail);
exact(schemas.subscribeShell.input, wire.resume);
for (const item of wire.items) exact(schemas.subscribeShell.output, item);
"""


def rename(thread, title):
    return {"type": TITLE, "commandId": str(uuid4()), "threadId": thread, "title": title}


def smoke(server, scratch):
    with launch(server, scratch, False) as (request, nonce, origin):
        cookie = sign_in(request, nonce)
        with open_socket(mint(request, cookie, origin), origin) as socket:
            expect_policy_closed(socket, rename(str(uuid4()), "Not admitted"))

    with launch(server, scratch, True) as (request, nonce, origin):
        cookie = sign_in(request, nonce)

        def fresh():
            return open_socket(mint(request, cookie, origin), origin)

        before = read_shell(request, cookie)
        project, = before["projects"]
        assert not before["threads"] and not before["archivedThreads"]
        thread = str(uuid4())
        start = create(project["id"], thread)
        start["modelSelection"]["instanceId"] = "dormant-shell-scratch"
        start["title"] = "Original generated title"
        first = rename(thread, "First generated title")
        second = rename(thread, "Latest generated café")
        same_title = rename(thread, second["title"])
        commands = [start, first, second, same_title]
        accepted, denied = [], []
        detail_request = {"threadId": thread}
        with fresh() as writer:
            for index, command in enumerate(commands, 1):
                reply = write(writer, command, f"command-{index}")
                assert reply == {
                    "_tag": "Success",
                    "value": {"sequence": before["snapshotSequence"] + index},
                }
                accepted.append({"command": command, "ack": reply["value"]})
                if index == 1:
                    initial = call(writer, PROJECTION, detail_request, "initial")
                    assert initial["_tag"] == "Success"
                    assert initial["value"]["thread"]["title"] == start["title"]

            foreign = rename(str(uuid4()), "Wrong generated thread")
            crossed = {"command": foreign, "error": typed_error(write(writer, foreign, "foreign"), foreign)}
            denied.append(crossed)
            changed = {**first, "title": "Conflicting replay"}
            denied.append({"command": changed, "error": typed_error(write(writer, changed, "conflict"), changed)})
            for index, row in enumerate(accepted):
                assert write(writer, row["command"], f"replay-{index}") == {"_tag": "Success", "value": row["ack"]}
            detail = call(writer, PROJECTION, detail_request, "latest")
            assert detail["_tag"] == "Success"

        with fresh() as unsupported:
            expect_policy_closed(unsupported, {
                **rename(thread, "Forbidden metadata"), "runtimeMode": "full-access",
            })

        after = read_shell(request, cookie)
        row, = after["threads"]
        assert after == {
            **before,
            "snapshotSequence": accepted[-1]["ack"]["sequence"],
            "threads": [row],
        }
        assert_delta(
            {"kind": "thread.updated", "sequence": after["snapshotSequence"], "location": "active", "thread": row},
            {**start, "title": same_title["title"]},
            after["snapshotSequence"],
        )
        projection = detail["value"]
        assert set(projection) == {"thread", "updatedAt", *EMPTY_COLLECTIONS}
        assert all(projection[key] == [] for key in EMPTY_COLLECTIONS)
        expected_thread = {
            **initial["value"]["thread"], "title": second["title"], "titleRenamed": True,
            "titleRegeneration": None, "updatedAt": row["updatedAt"],
        }
        assert projection["thread"] == expected_thread and projection["updatedAt"] == row["updatedAt"]

        resume = {"afterSequence": before["snapshotSequence"],
                  "knownProjectIdentities": before["projectIdentities"],
                  "requestCompletionMarker": True}
        items = []
        with fresh() as watch:
            subscribe(watch, "history", resume)
            while len(items) < len(commands) + 1:
                batch = chunk(watch, "history")
                assert len(items) + len(batch) <= len(commands) + 1
                items.extend(batch)
                control(watch, "Ack", "history")
            assert items[-1] == MARKER
            for item, accepted_row in zip(items[:-1], accepted, strict=True):
                scope = {**start, "title": accepted_row["command"]["title"]}
                assert_delta(item, scope, accepted_row["ack"]["sequence"])
            no_frame(watch)
            cancel(watch, "history")
        assert read_shell(request, cookie) == after
        return {"shells": [before, after], "accepted": accepted, "denied": denied,
                "detailRequest": detail_request, "detail": projection, "resume": resume, "items": items}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("pinned_source", type=Path)
    args = parser.parse_args()
    source = args.pinned_source.resolve(strict=True)
    git = ["git", "-C", str(source)]
    assert subprocess.check_output([*git, "rev-parse", "HEAD"], text=True, timeout=5).strip() == PINNED
    subprocess.run([*git, "diff", "--quiet", "HEAD", "--", "packages/contracts/src"],
                   check=True, timeout=5)
    with tempfile.TemporaryDirectory(prefix="t3-event-title-smoke-") as scratch:
        witness = smoke(args.server.resolve(strict=True), Path(scratch).resolve())
    subprocess.run(
        ["node", "--input-type=module", "--eval", CHECK, str(source)],
        input=json.dumps(witness), text=True, timeout=15, check=True,
    )
    print("Pinned title edits, unchanged replay receipts, and real historical shell titles passed.")


if __name__ == "__main__":
    main()
