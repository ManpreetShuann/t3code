"""Import a stopped T3 server's settled history into a fresh private Rust state directory."""
import argparse
import ctypes
import json
import os
import shutil
import sqlite3
import stat
import tempfile
import sys
from contextlib import closing
from pathlib import Path

SCHEMA = Path(__file__).resolve().parents[1] / "server/src/services/orchestration"
DATABASE = "statev2.sqlite"
# Order matters. The captured schema rebuilds search and item counts on insert.
TABLES = (
    "effect_sql_migrations", "projection_projects", "projection_threads",
    "projection_thread_messages", "projection_thread_sessions", "projection_thread_pull_requests",
    "orchestration_events", "orchestration_command_receipts",
    "orchestration_v2_events", "orchestration_v2_command_receipts",
    *("orchestration_v2_projection_" + name for name in (
        "threads", "runs", "run_attempts", "nodes", "provider_sessions", "provider_threads",
        "provider_turns", "runtime_requests", "messages", "plans", "turn_items",
        "checkpoint_scopes", "checkpoints", "context_handoffs", "context_transfers",
        "subagents", "metadata", "provider_session_bindings",
    )),
    "orchestration_v2_turn_item_positions", "orchestration_v2_legacy_imports",
    "orchestration_v2_effect_outbox", "pull_request_files_viewed", "pull_request_review_guides",
)


def stamp(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError(f"Expected a regular file without hard links at {path}")
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def inventory(source, settings, assets):
    for suffix in ("-wal", "-journal", "-shm"):
        if os.path.lexists(source / (DATABASE + suffix)):
            raise ValueError("SQLite sidecars found. Close the original server cleanly first.")
    files = {Path(DATABASE): stamp(source / DATABASE)}
    if settings:
        for name in ("settings.json", "keybindings.json"):
            if os.path.lexists(source / name):
                files[Path(name)] = stamp(source / name)
    if assets:
        for name in ("attachments", "themes"):
            root = source / name
            if not os.path.lexists(root):
                continue
            pending = [root]
            while pending:
                folder = pending.pop()
                if not stat.S_ISDIR(folder.lstat().st_mode):
                    raise ValueError(f"Unexpected directory link or file at {folder}")
                for child in folder.iterdir():
                    if stat.S_ISDIR(child.lstat().st_mode):
                        pending.append(child)
                    else:
                        files[child.relative_to(source)] = stamp(child)
    return files


def create_schema(db):
    schema = (SCHEMA / "schema.sql").read_bytes().decode()
    for statement in schema.split("\n--;\n"):
        if statement.strip():
            db.execute(statement)


def manifest():
    for line in (SCHEMA / "migrations.tsv").read_text().splitlines():
        if line:
            number, name = line.split("\t", 1)
            yield int(number), name


def import_history(source, target):
    # The source is offline and has no WAL. Immutable mode never creates locks
    # or shared-memory files next to it. Never run source DDL in the new store.
    with closing(sqlite3.connect(target, uri=True)) as db:
        db.execute("PRAGMA auto_vacuum=INCREMENTAL")
        db.execute("PRAGMA foreign_keys=ON")
        create_schema(db)
        db.execute("ATTACH DATABASE ? AS old", ((source / DATABASE).as_uri() + "?mode=ro&immutable=1",))
        actual = db.execute("SELECT migration_id,name FROM old.effect_sql_migrations ORDER BY migration_id")
        if list(actual) != list(manifest()):
            raise ValueError("Migration ledger differs from this Rust build. Use a matching checkout.")
        if db.execute("PRAGMA old.quick_check").fetchall() != [("ok",)]:
            raise ValueError("Original database failed integrity checks.")
        if db.execute("""SELECT 1 FROM old.orchestration_v2_projection_runs
                WHERE status IN ('preparing','starting','waiting','running','queued') LIMIT 1""").fetchone():
            raise ValueError("Finish or stop active runs and resolve queued messages before importing.")
        report = {}
        with db:
            for table in TABLES:
                columns = [row[1] for row in db.execute(f"PRAGMA main.table_info({table})")]
                if not columns or set(columns) != {row[1] for row in db.execute(f"PRAGMA old.table_info({table})")}:
                    raise ValueError(f"Incompatible table {table}")
                names = ",".join(f'"{c}"' for c in columns)
                where = ""
                if table == "orchestration_v2_effect_outbox":
                    where = " WHERE status IN ('succeeded','cancelled','failed')"
                    report["skipped_unsettled_effects"] = db.execute(
                        f"SELECT count(*) FROM old.{table} WHERE status IN ('pending','running')"
                    ).fetchone()[0]
                if target != ":memory:":
                    db.execute(f"INSERT INTO main.{table} ({names}) SELECT {names} FROM old.{table}{where}")
            for label, table in (("projects", "projection_projects"), ("threads", "orchestration_v2_projection_threads"),
                                 ("messages", "orchestration_v2_projection_messages")):
                count = db.execute(f"SELECT count(*) FROM old.{table}").fetchone()[0]
                if target != ":memory:" and db.execute(f"SELECT count(*) FROM main.{table}").fetchone()[0] != count:
                    raise ValueError(f"Row count mismatch for {label}")
                report[label] = count
        if db.execute("PRAGMA main.integrity_check").fetchall() != [("ok",)] or db.execute("PRAGMA main.foreign_key_check").fetchone():
            raise ValueError("Imported database failed validation.")
        return report


def publish(stage, destination):
    """Atomic rename that refuses to overwrite even an empty directory."""
    if os.name == "nt":
        stage.rename(destination)
        return
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform.startswith("linux") and hasattr(libc, "renameat2"):
        # AT_FDCWD and RENAME_NOREPLACE
        result = libc.renameat2(-100, os.fsencode(stage), -100, os.fsencode(destination), 1)
    elif sys.platform == "darwin" and hasattr(libc, "renamex_np"):
        # RENAME_EXCL
        result = libc.renamex_np(os.fsencode(stage), os.fsencode(destination), 4)
    else:
        raise ValueError("This platform lacks a supported exclusive directory rename.")
    if result:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(destination))


def migrate(source, destination, *, apply=False, settings=False, assets=False):
    if source.is_symlink() or not destination.name or destination.name in (".", ".."):
        raise ValueError("Use an explicit source directory and a fresh destination name.")
    source = source.resolve(strict=True)
    destination = destination.parent.resolve(strict=True) / destination.name
    if destination.is_relative_to(source) or os.path.lexists(destination):
        raise ValueError("Destination must be new and outside the original state directory.")
    files = inventory(source, settings, assets)
    if not apply:
        report = import_history(source, ":memory:")
    else:
        # Stage beside the destination. Never publish an incomplete database.
        with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
            stage = Path(temporary) / "state"
            stage.mkdir(mode=0o700)
            report = import_history(source, stage / DATABASE)
            (stage / DATABASE).chmod(0o600)
            for relative in files:
                if relative == Path(DATABASE):
                    continue
                path = stage / relative
                path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                with (source / relative).open("rb") as reader, path.open("xb") as writer:
                    shutil.copyfileobj(reader, writer)
                path.chmod(0o600)
            if inventory(source, settings, assets) != files:
                raise ValueError("Original state changed during copy. Stop the server and retry.")
            publish(stage, destination)
    return {**report, "asset_and_config_files": len(files) - 1, "applied": apply}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="original userdata directory containing statev2.sqlite")
    parser.add_argument("destination", type=Path, help="new directory to pass to --state-dir")
    parser.add_argument("--settings", action="store_true", help="also copy settings.json and keybindings.json")
    parser.add_argument("--assets", action="store_true", help="also copy attachments and themes")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true", help="write the copy (default is a dry run)")
    mode.add_argument("--dry-run", action="store_true", help="check compatibility and count rows only")
    args = parser.parse_args()
    try:
        print(json.dumps(migrate(args.source, args.destination, apply=args.apply,
                                 settings=args.settings, assets=args.assets)))
    except (ValueError, OSError, sqlite3.Error) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
