#!/usr/bin/env bash
# Generated, read-only end-to-end smoke for the two opt-in examples.
set -euo pipefail
umask 077
[[ $# == 2 && $1 == /* && $2 == /* && -x $1 && -x $2 ]] || {
    echo 'Pass the absolute paths of the server reader and native navigation examples.' >&2
    exit 2
}
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
scratch="$(mktemp -d /tmp/t3-copied-nav.XXXXXXXX)"
trap 'rm -rf -- "$scratch"' EXIT
python3 - "$root/server/src/services/orchestration/schema.sql" "$scratch/closed-copy.sqlite" <<'PY'
import json, sqlite3, sys
from pathlib import Path

schema = Path(sys.argv[1]).read_text(encoding="utf-8")
path = Path(sys.argv[2])
connection = sqlite3.connect(path)
for table in ("projection_projects", "orchestration_v2_projection_threads"):
    prefix = f"CREATE TABLE {table} ("
    statement = next(sql for sql in schema.split("\n--;\n") if sql.lstrip().startswith(prefix))
    connection.executescript(statement)
at = "2026-05-01T10:00:00.000Z"
for project, title in [("approved-fixture", "Generated project"), ("unapproved-fixture", "Other project")]:
    connection.execute(
        "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)"
        " VALUES (?,?,'not-a-workspace','[]',?,?)", (project, title, at, at)
    )
for thread, project, title in [
    ("alpha", "approved-fixture", "First saved thread"),
    ("beta", "approved-fixture", "Second saved thread"),
    ("foreign", "unapproved-fixture", "Do not disclose"),
]:
    payload = json.dumps({"id": thread,"projectId": project,"title": title,
                          "updatedAt": at,"archivedAt": None,"deletedAt": None})
    connection.execute(
        "INSERT INTO orchestration_v2_projection_threads"
        " (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,"
        " created_at,updated_at,payload_json)"
        " VALUES (?,?,?,'fixture','approval-required','default',?,?,?)",
        (thread, project, title, at, at, payload),
    )
connection.commit()
connection.close()
path.chmod(0o600)
PY
before="$(sha256sum -- "$scratch/closed-copy.sqlite")"
"$1" --copied-snapshot "$scratch/closed-copy.sqlite" --project approved-fixture >"$scratch/frame.json"
receipt="$("$2" --project-id approved-fixture --headless <"$scratch/frame.json")"
[[ "$receipt" == 'Native copied project catalog verified exact saved-thread navigation.' ]]
if "$2" --project-id unapproved-fixture --headless <"$scratch/frame.json" >/dev/null 2>&1; then
    echo 'Native view accepted an unapproved project frame.' >&2
    exit 1
fi
[[ "$(sha256sum -- "$scratch/closed-copy.sqlite")" == "$before" ]]
for suffix in journal wal shm; do
    [[ ! -e "$scratch/closed-copy.sqlite-$suffix" ]]
done
printf '%s\n' "$receipt"
