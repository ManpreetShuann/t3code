"""Prove that the GPUI preview's native live transport receives and resumes real updates."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_native_thread import TRANSCRIPT, server_for

MESSAGE = "Delivered over the native live socket 🦀"


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=True, writable=True) as (address, env):
            result = subprocess.run(
                [desktop.resolve(), "--server", address, f"--watch-test-message={MESSAGE}"],
                env=env, text=True, capture_output=True, timeout=30,
            )
            assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
            assert result.returncode == 0, result.stderr
            connected, live, resumed = map(json.loads, result.stdout.splitlines())
    assert connected == {"event": "connected", "sequence": 2, "messages": TRANSCRIPT[1:]}
    assert live == {
        "event": "live",
        "sequence": 4,
        "messages": TRANSCRIPT[1:] + [MESSAGE, f"Fixture reply: {MESSAGE}"],
    }
    assert resumed == {
        "event": "resumed",
        "sequence": 6,
        "messages": live["messages"] + [
            "Queued while disconnected", "Fixture reply: Queued while disconnected",
        ],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native live transport verified an open-socket turn, snapshot dedupe, and cursor catch-up.")
