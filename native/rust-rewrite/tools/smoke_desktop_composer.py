"""Exercise the GPUI composer's native transport on a disposable loopback server."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from smoke_native_thread import TRANSCRIPT, read, server_for


PROMPT = "Native composer smoke test 🦀"


def send(desktop, address, env):
    result = subprocess.run(
        [
            desktop.resolve(),
            "--server",
            address,
            "--print-test-thread",
            f"--send-test-message={PROMPT}",
        ],
        env=env,
        text=True,
        capture_output=True,
        timeout=20,
    )
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
    return result


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=True) as (address, env):
            result = send(desktop, address, env)
            assert result.returncode != 0 and not result.stdout
            assert "read-only" in result.stderr

        # The first process couldn't add a message. The writable process
        # authenticates once, sends via the existing local session and uses
        # a fresh WebSocket ticket to read the updated transcript.
        expected = TRANSCRIPT + [PROMPT, f"Fixture reply: {PROMPT}"]
        with server_for(server, state, fixture=True, writable=True) as (address, env):
            result = send(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert result.stdout.splitlines() == expected

        with server_for(server, state, fixture=True) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert result.stdout.splitlines() == expected


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native composer transport verified read-only denial, send, and reload after restart.")
