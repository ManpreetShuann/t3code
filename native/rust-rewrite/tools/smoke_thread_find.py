"""Check loaded-message search in the native client against disposable loopback."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from smoke_native_thread import server_for


SUCCESS = "Native thread find verified loaded-message matches and navigation."
FIXTURE_DB = "native-fixture.sqlite"


def find(desktop, address, env):
    result = subprocess.run(
        [desktop.resolve(), "--server", address, "--check-test-thread-find"],
        env=env, text=True, capture_output=True, timeout=15,
    )
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in result.stdout + result.stderr
    return result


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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native thread search verified over disposable authenticated loopback.")
