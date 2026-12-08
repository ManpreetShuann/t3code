"""Check the pinned original shell stream with real disposable loopback events."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from uuid import uuid4

from smoke_original_event_shell import launch, read_shell
from smoke_original_thread_create import PINNED, create, denied_method, sign_in
from smoke_original_thread_rename import mint, open_socket, write

METHOD = "orchestration.subscribeShell"
MARKER = {"kind": "synchronized"}
FALLBACK = {"kind": "snapshot-required"}
CHECK_CODEC = r"""
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const contracts = join(process.argv[1], 'packages/contracts');
const require = createRequire(join(contracts, 'package.json'));
const Schema = await import(pathToFileURL(require.resolve('effect/Schema')).href);
const { OrchestrationV2RpcSchemas: schemas } =
  await import(pathToFileURL(join(contracts, 'src/orchestrationV2.ts')).href);
const { inputs, items } = JSON.parse(readFileSync(0, 'utf8'));
const decode = (schema, value) =>
  Schema.decodeUnknownSync(Schema.toCodecJson(schema), {onExcessProperty:'error'})(value);
for (const input of inputs) decode(schemas.subscribeShell.input, input);
for (const item of items) decode(schemas.subscribeShell.output, item);
"""


def subscribe(socket, request_id, options):
    socket.send(json.dumps({
        "_tag": "Request", "id": request_id, "tag": METHOD,
        "payload": options, "headers": [],
    }))


def control(socket, tag, request_id):
    frame = {"_tag": tag, "requestId": request_id}
    if tag == "Interrupt":
        frame["interruptors"] = []
    socket.send(json.dumps(frame))


def recv(socket, request_id, tag):
    frame = json.loads(socket.recv(timeout=4))
    assert frame["_tag"] == tag and frame["requestId"] == request_id
    return frame


def chunk(socket, request_id):
    values = recv(socket, request_id, "Chunk")["values"]
    assert values
    return values


def no_frame(socket):
    try:
        socket.recv(timeout=0.2)
    except TimeoutError:
        return
    raise AssertionError("Received an unsolicited or unacknowledged shell frame.")


def cancel(socket, request_id):
    control(socket, "Interrupt", request_id)
    exit_value = recv(socket, request_id, "Exit")["exit"]
    assert exit_value["_tag"] == "Failure"
    assert [item["_tag"] for item in exit_value["cause"]] == ["Interrupt"]


def rpc_create(writer, project, number):
    command = create(project, str(uuid4()))
    command["title"] = f"Disposable live thread {number}"
    command["modelSelection"]["instanceId"] = "dormant-shell-scratch"
    exit_value = write(writer, command, f"create-{number}")
    assert exit_value["_tag"] == "Success"
    sequence = exit_value["value"]["sequence"]
    assert isinstance(sequence, int) and sequence > 0
    return command, sequence


def assert_delta(item, command, sequence):
    assert set(item) == {"kind", "sequence", "location", "thread"}
    assert item["kind"] == "thread.updated" and item["location"] == "active"
    assert item["sequence"] == sequence
    thread = item["thread"]
    assert thread["id"] == command["threadId"]
    for field in ("projectId", "title", "createdBy", "creationSource", "modelSelection",
                  "runtimeMode", "interactionMode", "branch", "worktreePath"):
        assert thread[field] == command[field]
    assert thread["status"] == "idle"
    assert thread["activeRunId"] is thread["latestRunId"] is None
    assert thread["itemCount"] == thread["visibleItemCount"] == 0


def smoke(server, scratch):
    start_options = {"requestCompletionMarker": True}
    observed_inputs = [start_options]
    observed_items = []
    with launch(server, scratch, False) as (request, nonce, origin):
        cookie = sign_in(request, nonce)
        with open_socket(mint(request, cookie, origin), origin) as ordinary:
            denied_method(ordinary, METHOD, start_options)

    with launch(server, scratch, True) as (request, nonce, origin):
        cookie = sign_in(request, nonce)

        def fresh():
            return open_socket(mint(request, cookie, origin), origin)

        boot = read_shell(request, cookie)
        project, = boot["projects"]
        with fresh() as cold:
            subscribe(cold, "cold", start_options)
            initial, marker = chunk(cold, "cold")
            observed_items.extend([initial, marker])
            assert initial["kind"] == "snapshot" and marker == MARKER
            assert initial["snapshot"] == {
                key: value for key, value in boot.items() if key != "projectIdentities"
            }
            control(cold, "Ack", "cold")
            cancel(cold, "cold")

        # Original two-stage startup: exact HTTP head, then one socket
        # subscription from that real watermark. The writer uses a separate
        # authenticated one-use ticket and sends only actual create commands.
        at_head = {
            "afterSequence": boot["snapshotSequence"],
            "knownProjectIdentities": boot["projectIdentities"],
            "requestCompletionMarker": True,
        }
        observed_inputs.append(at_head)
        with fresh() as observer, fresh() as writer:
            subscribe(observer, "live", at_head)
            assert chunk(observer, "live") == [MARKER]
            first_command, first_seq = rpc_create(writer, project["id"], 1)
            assert first_seq > boot["snapshotSequence"]
            control(observer, "Ack", "not-live")
            control(observer, "Interrupt", "not-live")
            no_frame(observer)  # wrong controls cannot release/cancel the live marker
            control(observer, "Ack", "live")
            first, = chunk(observer, "live")
            assert_delta(first, first_command, first_seq)
            first_shell = read_shell(request, cookie)
            assert first_shell["snapshotSequence"] == first_seq
            assert first_shell["threads"] == [first["thread"]]

            second_command, second_seq = rpc_create(writer, project["id"], 2)
            assert second_seq > first_seq
            no_frame(observer)  # one unacknowledged data chunk, not a queue
            control(observer, "Ack", "live")
            second, = chunk(observer, "live")
            assert_delta(second, second_command, second_seq)
            final_shell = read_shell(request, cookie)
            assert final_shell["snapshotSequence"] == second_seq
            assert {thread["id"]: thread for thread in final_shell["threads"]} == {
                first_command["threadId"]: first["thread"],
                second_command["threadId"]: second["thread"],
            }
            observed_items.extend([first, second])
            control(observer, "Ack", "live")
            cancel(observer, "live")

        resume = {
            "afterSequence": first_seq,
            "knownProjectIdentities": boot["projectIdentities"],
            "requestCompletionMarker": True,
        }
        observed_inputs.append(resume)
        with fresh() as replay:
            subscribe(replay, "replay", resume)
            assert chunk(replay, "replay") == [second, MARKER]
            control(replay, "Ack", "replay")
            cancel(replay, "replay")

        future = {"afterSequence": second_seq + 1, "httpSnapshotFallback": True}
        observed_inputs.append(future)
        with fresh() as rejected_cursor:
            subscribe(rejected_cursor, "future", future)
            assert chunk(rejected_cursor, "future") == [FALLBACK]
            control(rejected_cursor, "Ack", "future")
            assert recv(rejected_cursor, "future", "Exit")["exit"]["_tag"] == "Success"
        observed_items.append(FALLBACK)
        assert read_shell(request, cookie) == final_shell

    return {"inputs": observed_inputs, "items": observed_items}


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
    with tempfile.TemporaryDirectory(prefix="t3-original-shell-stream-") as temporary:
        witness = smoke(args.server.resolve(strict=True), Path(temporary).resolve())
    subprocess.run(
        ["node", "--input-type=module", "--eval", CHECK_CODEC, str(source)],
        input=json.dumps(witness), text=True, timeout=15, check=True,
    )
    print("Pinned original shell snapshot, committed deltas, ACK gate, replay and fallback passed.")


if __name__ == "__main__":
    main()
