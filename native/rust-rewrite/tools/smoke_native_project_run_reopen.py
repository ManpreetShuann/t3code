"""Run the native composer through completion, Stop and a read-only restart.

Both processes use fresh private scratch state and explicitly enabled
provider-free synthetic chat. This does not cover the ephemeral wire modes.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile

from smoke_local_workspace import clean_env
from smoke_native_project_chat import launch

SEED = "Native synthetic project streaming and Stop verified."
REOPEN = "Native synthetic project history and empty Stop receipt restored after restart."


def native(desktop, address, nonce, flag, expected, *, reopen=False):
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
    if reopen:
        env["T3_NATIVE_REOPEN_LIFECYCLE"] = nonce
    result = subprocess.run(
        [str(desktop), "--server", address, flag],
        env=env, capture_output=True, text=True, timeout=24, check=False,
    )
    if result.returncode or result.stdout.splitlines() != [expected] or result.stderr:
        raise RuntimeError(f"Native {'reopen' if reopen else 'initial'} fixture check failed "
                           f"(exit {result.returncode}): {result.stderr.strip()[:200]}")


def smoke(server, desktop):
    with tempfile.TemporaryDirectory(prefix="t3-native-run-reopen-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        with launch(server, state, True) as (_, first_nonce, address):
            native(desktop, address, first_nonce, "--check-native-project-run", SEED)
        with launch(server, state, True) as (_, second_nonce, address):
            assert second_nonce != first_nonce
            native(desktop, address, second_nonce,
                   "--check-native-project-run-reopen", REOPEN, reopen=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    parser.add_argument("desktop", type=Path, help="Built t3-native-desktop executable.")
    args = parser.parse_args()
    smoke(args.server.resolve(), args.desktop.resolve())
    print("Fresh Rust server and native client reopened exact history and Stop receipt without re-sending.")
