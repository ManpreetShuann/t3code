"""Use the GPUI binary's transcript client against a disposable Rust server."""
import argparse
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile

TRANSCRIPT = [
    "Release launch check",
    "Does the release open?",
    "The release opens and shows this thread.",
]


@contextmanager
def server_for(server, state, fixture, writable=False):
    nonce = secrets.token_hex(32)
    env = {**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
    args = [server.resolve(), "--listen", "127.0.0.1:0", "--state-dir", state]
    if fixture:
        args.append("--test-thread-fixture")
    if writable:
        args.append("--test-turn-submit")
    with subprocess.Popen(args, env=env, stderr=subprocess.PIPE, text=True) as proc:
        try:
            line = proc.stderr.readline()
            assert line.startswith("Listening on http://"), "Disposable server did not start."
            yield line.split()[2].removeprefix("http://"), env
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def read(desktop, address, env):
    result = subprocess.run(
        [desktop.resolve(), "--server", address, "--print-test-thread"],
        env=env, text=True, capture_output=True, timeout=15,
    )
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
    return result


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        db = Path(state) / "native-fixture.sqlite"
        with server_for(server, state, fixture=False) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode != 0 and not result.stdout
            assert not db.exists(), "Server created a fixture store without opt-in."

        with server_for(server, state, fixture=True) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert result.stdout.splitlines() == TRANSCRIPT
            reused = read(desktop, address, env)
            assert reused.returncode != 0 and not reused.stdout
            assert "Test sign-in failed" in reused.stderr

        # Simulate a committed synthetic record before restarting. The app does
        # not accept any client-side write operations in this porting slice.
        with closing(sqlite3.connect(db)) as connection, connection:
            (encoded,) = connection.execute("SELECT body FROM fixture_turn_item WHERE seq = 2").fetchone()
            record = json.loads(encoded)
            record["text"] = "Stored test message survived restart."
            connection.execute("UPDATE fixture_turn_item SET body = ? WHERE seq = 2", (json.dumps(record),))

        with server_for(server, state, fixture=True) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert result.stdout.splitlines() == TRANSCRIPT[:2] + [record["text"]]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    options = parser.parse_args()
    check(options.server, options.desktop)
    print("Native transcript client passed opt-in, one-time login, and SQLite restart checks.")
