"""Check loaded and stored thread search against a disposable loopback server."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc
from smoke_native_thread import server_for


SUCCESS = "Native thread find verified loaded-message matches and navigation."
HISTORY_SUCCESS = "Native thread find verified earlier stored messages beyond the loaded page."
EARLY_MARKER = "early-history-search-marker"
THREAD_ID = "launch-check-thread"
HISTORY_TURNS = 12
FIXTURE_DB = "native-fixture.sqlite"


def find(desktop, address, env, *, history=False):
    mode = "--check-test-thread-find-history" if history else "--check-test-thread-find"
    result = subprocess.run(
        [desktop.resolve(), "--server", address, mode],
        env=env, text=True, capture_output=True, timeout=15,
    )
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
    return result


def seed_history(server, state):
    with server_for(server, state, fixture=True, writable=True) as (address, env):
        with login(address, env, True) as socket:
            for index in range(HISTORY_TURNS):
                text = EARLY_MARKER if index == 0 else f"Later search fixture message {index}"
                receipt = rpc(socket, "orchestration.dispatchCommand", {
                    "threadId": THREAD_ID,
                    "type": "message.dispatch",
                    "commandId": f"native-find-history-command-{index}",
                    "messageId": f"native-find-history-user-{index}",
                    "createdBy": "user",
                    "creationSource": "web",
                    "dispatchMode": {"type": "start_immediately"},
                    "attachments": [],
                    "text": text,
                }, f"append-{index}")["exit"]
                assert receipt["_tag"] == "Success"
                assert receipt["value"]["sequence"] == 3 + 2 * index

            snapshot = rpc(socket, "orchestration.subscribeThread", {
                "threadId": THREAD_ID,
                "acceptBoundedSnapshot": True,
            }, "verify-recent-page")["values"][0]
            assert snapshot["kind"] == "snapshot"
            assert snapshot["snapshotSequence"] == 2 + 2 * HISTORY_TURNS
            assert snapshot["hasMoreHistory"]
            recent = snapshot["projection"]["visibleTurnItems"]
            assert len(recent) == 20
            assert all(EARLY_MARKER not in row["item"]["text"] for row in recent)


def check(server, desktop):
    with tempfile.TemporaryDirectory(prefix="t3-thread-find-") as state:
        db = Path(state) / FIXTURE_DB
        with server_for(server, state, fixture=False) as (address, env):
            remote = find(desktop, "192.0.2.1:443", env)
            assert remote.returncode == 2 and not remote.stdout
            assert "use a loopback socket with a nonzero port" in remote.stderr

            disabled = find(desktop, address, env)
            assert disabled.returncode == 1 and not disabled.stdout and disabled.stderr
            assert not db.exists(), "Default server created a fixture store."

        with server_for(server, state, fixture=True) as (address, env):
            result = find(desktop, address, env)
            assert result.returncode == 0, result.stderr
            assert result.stdout.splitlines() == [SUCCESS] and not result.stderr
            assert db.is_file(), "The client did not exercise the disposable fixture."

            replay = find(desktop, address, env)
            assert replay.returncode == 1 and not replay.stdout
            assert "Test sign-in failed" in replay.stderr

        seed_history(server, state)
        # Restart with a fresh, read-only one-use session. The native command
        # must find the first user message and fixture echo in stored history,
        # not in the recent page proved marker-free above.
        with server_for(server, state, fixture=True) as (address, env):
            history = find(desktop, address, env, history=True)
            assert history.returncode == 0, history.stderr
            assert history.stdout.splitlines() == [HISTORY_SUCCESS] and not history.stderr


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native thread search verified recent and stored messages over disposable loopback.")
