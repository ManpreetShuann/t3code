"""Export the original desktop smoke-test thread into a Rust wire fixture.

This utility opens only the checked-in synthetic database, read-only. It has
no input path so it cannot be used to export a real installation's state.
"""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3

ROOT = Path(__file__).resolve().parents[3]
DB = ROOT / "scripts/fixtures/desktop-launch/statev2.sqlite"
OUTPUT = Path(__file__).resolve().parents[1] / "server/fixtures/launch-thread.json"
THREAD = "launch-check-thread"


def export():
    with closing(sqlite3.connect(f"{DB.as_uri()}?mode=ro&immutable=1", uri=True)) as db:
        (thread,) = db.execute(
            "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id = ?",
            (THREAD,),
        ).fetchone()
        items = [
            json.loads(payload) for (payload,) in db.execute(
                """SELECT turn_item.payload_json
                   FROM orchestration_v2_turn_item_positions AS position
                   JOIN orchestration_v2_projection_turn_items AS turn_item
                     ON turn_item.turn_item_id = position.turn_item_id
                    AND turn_item.thread_id = position.thread_id
                   WHERE position.thread_id = ? ORDER BY position.ordinal""",
                (THREAD,),
            )
        ]
    if [item["type"] for item in items] != ["user_message", "assistant_message"]:
        raise ValueError("Original desktop launch fixture no longer has its expected two turns.")
    return {
        "sourceSha256": hashlib.sha256(DB.read_bytes()).hexdigest(),
        "thread": json.loads(thread),
        "turnItems": items,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    expected = json.dumps(export(), indent=2, ensure_ascii=False, sort_keys=True) + "\n"
    if args.check:
        if OUTPUT.read_text(encoding="utf-8") != expected:
            parser.error("Rust launch data is stale. Re-run the export and review changes.")
    else:
        OUTPUT.write_text(expected, encoding="utf-8")


if __name__ == "__main__":
    main()
