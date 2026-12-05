"""Exercise fixture-only compatibility projection and its history bounds."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc
from smoke_native_thread import server_for


def smoke(binary, verify_original_schema):
    method = "orchestration.getThreadProjection"
    thread = {"threadId": "launch-check-thread"}
    with tempfile.TemporaryDirectory() as state:
        with server_for(binary, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            for index in range(11):
                command = {
                    **thread,
                    "type": "message.dispatch",
                    "commandId": f"projection-{index}",
                    "messageId": f"projection-user-{index}",
                    "createdBy": "user",
                    "creationSource": "web",
                    "dispatchMode": {"type": "start_immediately"},
                    "attachments": [],
                    "text": f"Prompt {index}",
                }
                result = rpc(socket, "orchestration.dispatchCommand", command, f"send-{index}")
                assert result["exit"]["_tag"] == "Success"

        # Read does not require the synthetic write scope.
        with server_for(binary, state, fixture=True) as (address, env), login(address, env, False) as socket:
            reply = rpc(socket, method, thread, "projection")["exit"]
            assert reply["_tag"] == "Success"
            projection = reply["value"]
            items = projection["turnItems"]
            assert len(items) == 20, len(items)
            assert items[0]["text"] == "Prompt 1"
            assert items[-1]["text"] == "Fixture reply: Prompt 10"
            assert [row["position"] for row in projection["visibleTurnItems"]] == list(range(20))
            assert [row["item"] for row in projection["visibleTurnItems"]] == items

            unknown = {"threadId": "missing-fixture"}
            missing = rpc(socket, method, unknown, "invalid")["exit"]
            assert missing["_tag"] == "Failure"
            error = missing["cause"][0]["error"]
            assert error["_tag"] == "OrchestrationV2GetThreadProjectionError"
            assert error["threadId"] == unknown["threadId"]

        if verify_original_schema:
            checker = Path(__file__).with_name("verify-thread-projection-schema.mjs")
            subprocess.run(["node", str(checker)], input=json.dumps({
                "input": thread, "output": projection, "error": error,
            }), text=True, check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    opts = parser.parse_args()
    smoke(opts.server, opts.verify_original_schema)
    print("Authenticated fixture projection, history bound, and missing-thread error checks passed.")
