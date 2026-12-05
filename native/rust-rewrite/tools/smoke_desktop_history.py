"""Exercise the native bounded/history client and its merge with the live stream."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc
from smoke_native_thread import TRANSCRIPT, server_for

THREAD_ID = "launch-check-thread"


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            for index in range(12):
                result = rpc(socket, "orchestration.dispatchCommand", {
                    "threadId": THREAD_ID, "type": "message.dispatch",
                    "commandId": f"native-history-{index}",
                    "messageId": f"native-history-user-{index}",
                    "createdBy": "user", "creationSource": "web",
                    "dispatchMode": {"type": "start_immediately"},
                    "attachments": [], "text": f"History {index}",
                }, f"send-{index}")["exit"]
                assert result["_tag"] == "Success"

        # After a restart, the native desktop gets a fresh one-use login.
        with server_for(server, state, fixture=True, writable=True) as (address, env):
            result = subprocess.run(
                [desktop.resolve(), "--server", address, "--check-test-history"],
                env=env, text=True, capture_output=True, timeout=30,
            )
            assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
            assert result.returncode == 0, result.stderr
            recent, loaded, preserved = map(json.loads, result.stdout.splitlines())

    expected = TRANSCRIPT[1:] + [
        text for index in range(12) for text in (f"History {index}", f"Fixture reply: History {index}")
    ]
    assert recent == {"event": "recent", "sequence": 26, "messages": expected[-20:]}
    assert loaded == {"event": "older-loaded", "sequence": 26, "messages": expected}
    assert preserved == {
        "event": "older-preserved",
        "sequence": 28,
        "messages": expected + ["History check live turn", "Fixture reply: History check live turn"],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native bounded history, older-page merge, live send and reconnect verified over loopback.")
