"""Check the native Files client's authenticated fixture path without a display."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from smoke_native_thread import server_for


def read(desktop, address, env):
    result = subprocess.run(
        [desktop.resolve(), "--server", address, "--check-test-files"],
        env=env, text=True, capture_output=True, timeout=12,
    )
    output = result.stdout + result.stderr
    assert env["T3_NATIVE_DESKTOP_BOOTSTRAP"] not in output
    assert "t3_native_" not in output
    return result


def check(server, desktop):
    with tempfile.TemporaryDirectory() as state:
        with server_for(server, state, fixture=False) as (address, env):
            remote = read(desktop, "192.0.2.1:443", env)
            assert remote.returncode == 2 and not remote.stdout
            assert "use a loopback socket with a nonzero port" in remote.stderr
            result = read(desktop, address, env)
            assert result.returncode == 1 and not result.stdout
            assert "Test workspace files are not enabled." in result.stderr
            assert not (Path(state) / "native-fixture.sqlite").exists()

        with server_for(server, state, fixture=True) as (address, env):
            result = read(desktop, address, env)
            assert result.returncode == 0 and not result.stderr
            assert result.stdout.splitlines() == ["Read fixture Files metadata through the native client."]
            reused = read(desktop, address, env)
            assert reused.returncode == 1 and not reused.stdout
            assert "Test sign-in failed" in reused.stderr


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native Files fixture verified for loopback, opt-in and one-time sign-in.")
