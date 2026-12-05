"""Check the native sidebar's authenticated HTTP path without opening a display."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc
from smoke_native_thread import server_for


def run(desktop, address, env):
    result = subprocess.run(
        [desktop.resolve(), "--server", address, "--print-test-sidebar"],
        env=env, text=True, capture_output=True, timeout=12,
    )
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
    assert "t3_native_" not in result.stdout + result.stderr
    return result


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=False) as (address, env):
            result = run(desktop, address, env)
            assert result.returncode != 0 and not result.stdout
            assert "Could not load the local fixture sidebar." in result.stderr

        with server_for(server, state, fixture=True, writable=True) as (address, env), login(address, env, True) as socket:
            response = rpc(socket, "orchestration.dispatchCommand", {
                "type": "message.dispatch", "threadId": "launch-check-thread",
                "commandId": "sidebar-native-command", "messageId": "sidebar-native-message",
                "createdBy": "user", "creationSource": "web", "attachments": [],
                "dispatchMode": {"type": "start_immediately"}, "text": "Sidebar smoke",
            }, "dispatch")["exit"]
            assert response["_tag"] == "Success"

        with server_for(server, state, fixture=True) as (address, env):
            result = run(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert json.loads(result.stdout) == {
                "sequence": 4, "project": "Launch Check", "thread": "Release launch check",
            }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native fixture sidebar, read-only loopback session, restart and opt-in isolation verified.")
