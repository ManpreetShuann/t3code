"""Verify three pages of completed synthetic history through the native desktop.

The first Rust listener seeds a private generated catalog. A fresh Rust listener
reopens the same directory only for the read-only headless desktop diagnostic.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile
from uuid import uuid4

from smoke_local_workspace import clean_env
from smoke_native_project_chat import (
    DISPATCH, PAGE_SIZE, command, expect, launch, login, path, send, turn,
)

TOTAL = 19
EXPECTED_LINE = "Native project reopened all completed history without duplicates."


def seed(binary, state):
    project_id, thread_id = str(uuid4()), str(uuid4())
    history = path(thread_id)
    inputs = [send(f"Completed older message {number} café") for number in range(1, TOTAL + 1)]
    expected = [turn(ordinal, payload) for ordinal, payload in enumerate(inputs, 1)]

    with launch(binary, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project_id, title="Synthetic older-history project",
        ), cookie), 200)
        expect(request("POST", DISPATCH, command(
            "thread.create", projectId=project_id, threadId=thread_id,
            title="Synthetic older-history thread",
        ), cookie), 200)
        assert expect(request("GET", history, headers=cookie), 200) == {
            "turns": [], "before": None,
        }
        for payload, saved in zip(inputs, expected, strict=True):
            assert expect(request("POST", history, payload, cookie), 200) == saved

        # Check the seeded HTTP contract independently from the native
        # accumulation check: newest first by page, oldest first within page.
        before = None
        collected = []
        for high, more in [(TOTAL, True), (TOTAL - PAGE_SIZE, True), (TOTAL - 2 * PAGE_SIZE, False)]:
            low = max(0, high - PAGE_SIZE)
            route = history if before is None else f"{history}?before={before}"
            page = expect(request("GET", route, headers=cookie), 200)
            next_cursor = low + 1 if more else None
            assert page == {"turns": expected[low:high], "before": next_cursor}
            collected[0:0] = page["turns"]
            before = next_cursor
        assert before is None and collected == expected
    return thread_id


def smoke(binary, desktop):
    with tempfile.TemporaryDirectory(prefix="t3-native-older-history-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        thread_id = seed(binary, state)

        # The desktop owns the new listener's one-use bootstrap. The script
        # never issues HTTP writes or replays the seeded commands here.
        with launch(binary, state, True) as (_, nonce, address):
            result = subprocess.run(
                [str(desktop), "--server", address, "--check-native-projects",
                 "--check-native-project-older-history", thread_id],
                env={**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
                     "T3_NATIVE_OLDER_HISTORY_LIFECYCLE": nonce,
                     "TMPDIR": str(state.parent)},
                cwd=state.parent,
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
            )
            assert result.returncode == 0, "The native older-history diagnostic failed."
            assert result.stdout.splitlines() == [EXPECTED_LINE] and not result.stderr, (
                "The native older-history diagnostic returned unexpected output."
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    parser.add_argument("--desktop", required=True, type=Path, help="Built t3-native-desktop executable.")
    args = parser.parse_args()
    smoke(args.server.resolve(), args.desktop.resolve())
    print(EXPECTED_LINE)
