#!/usr/bin/env bash
# Generated, read-only end-to-end smoke for the opt-in examples.
set -euo pipefail
umask 077
[[ ( $# == 2 || $# == 3 ) && $1 == /* && $2 == /* && -x $1 && -x $2 ]] || {
    echo 'Pass the absolute server reader and native navigation paths, optionally the native text viewer.' >&2
    exit 2
}
if [[ $# == 3 && ( $3 != /* || ! -x $3 ) ]]; then
    echo 'The native text viewer must be a runnable absolute path.' >&2
    exit 2
fi
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
scratch="$(mktemp -d /tmp/t3-copied-nav.XXXXXXXX)"
trap 'rm -rf -- "$scratch"' EXIT
python3 - "$root/server/src/services/orchestration/schema.sql" "$scratch/closed-copy.sqlite" <<'PY'
import json, sqlite3, sys
from pathlib import Path

schema = Path(sys.argv[1]).read_text(encoding="utf-8")
path = Path(sys.argv[2])
connection = sqlite3.connect(path)
for table in ("projection_projects", "orchestration_v2_projection_threads",
              "orchestration_v2_projection_runs", "orchestration_v2_projection_turn_items"):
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
    ("title-only", "approved-fixture", "Unapproved title-only thread"),
    ("foreign", "unapproved-fixture", "Do not disclose"),
]:
    payload = json.dumps({"id": thread,"projectId": project,"title": title,
                          "updatedAt": at,"archivedAt": None,"deletedAt": None,"forkedFrom": None})
    connection.execute(
        "INSERT INTO orchestration_v2_projection_threads"
        " (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,"
        " created_at,updated_at,payload_json)"
        " VALUES (?,?,?,'fixture','approval-required','default',?,?,?)",
        (thread, project, title, at, at, payload),
    )
for thread in ("alpha", "beta", "foreign"):
    run = f"run-{thread}"
    payload = json.dumps({"id": run, "threadId": thread, "status": "completed"})
    connection.execute(
        "INSERT INTO orchestration_v2_projection_runs"
        " (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)"
        " VALUES (?, ?, 1, 'fixture', 'completed', ?, ?)", (run, thread, at, payload),
    )
    for ordinal, kind, text in [
        (100, "user_message", "Generated question with literal <example> text"),
        (101, "assistant_message", "Generated stored response"),
    ]:
        if thread != "alpha":
            text = f"{thread} only: {text}"
        item = f"item-{thread}-{ordinal}"
        payload = json.dumps({
            "id": item, "threadId": thread, "runId": run, "ordinal": ordinal, "type": kind,
            "status": "completed", "updatedAt": at, "messageId": f"message-{thread}-{ordinal}",
            "text": text, "createdBy": "user", "inputIntent": "turn_start", "streaming": False,
        })
        connection.execute(
            "INSERT INTO orchestration_v2_projection_turn_items"
            " (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)"
            " VALUES(?,?,?,?,?,'completed',?,?)", (item, thread, run, ordinal, kind, at, payload),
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
if [[ $# == 3 ]]; then
    "$1" --copied-snapshot "$scratch/closed-copy.sqlite" --project approved-fixture --thread alpha >"$scratch/thread.json"
    text_receipt="$("$3" --project-id approved-fixture --thread-id alpha --headless <"$scratch/thread.json")"
    [[ "$text_receipt" == 'Native copied thread verified two scoped saved text items.' ]]
    if "$1" --copied-snapshot "$scratch/closed-copy.sqlite" --project approved-fixture --thread foreign >/dev/null 2>&1 ||
       "$3" --project-id approved-fixture --thread-id beta --headless <"$scratch/thread.json" >/dev/null 2>&1; then
        echo 'The original text preview accepted a crossed project or thread scope.' >&2
        exit 1
    fi
    printf '%s\n' "$text_receipt"
fi
# Compose the offline bundle through the same two executables. Approvals
# are supplied separately at both ends, never inferred from the saved rows.
snapshot="$scratch/closed-copy.sqlite"
bundle="$scratch/bundle.bin"
"$1" --copied-snapshot "$snapshot" --project approved-fixture --bundle \
    --thread alpha --thread beta >"$bundle"
bundle_view=("$2" --bundle --project-id approved-fixture --headless)
bundle_receipt="$("${bundle_view[@]}" --approved-thread-id alpha --approved-thread-id beta <"$bundle")"
[[ "$bundle_receipt" == 'Native copied project bundle verified scoped saved text navigation.' ]]

# One approval is also valid, without silently pulling other text.
"$1" --copied-snapshot "$snapshot" --project approved-fixture --bundle \
    --thread alpha >"$scratch/single.bin"
[[ "$("${bundle_view[@]}" --approved-thread-id alpha <"$scratch/single.bin")" == "$bundle_receipt" ]]

# Non-roster metadata is available for navigation, but neither foreign
# metadata, workspace roots, nor any unapproved transcript may be present.
python3 - "$bundle" "$scratch" <<'PYBUNDLE'
import json, struct, sys
from pathlib import Path

frame = Path(sys.argv[1]).read_bytes()
for expected in (b"Unapproved title-only thread", b"Generated stored response",
                 b"beta only: Generated stored response"):
    assert expected in frame, expected
for refused in (b"foreign only:", b"Do not disclose", b"not-a-workspace"):
    assert refused not in frame, refused

# Re-encode well-formed records with mismatched identities and titles,
# so these failures test data binding rather than just a bad magic byte.
magic = b"T3CB\x01"
assert frame.startswith(magic)
position = len(magic)
records = []
while position < len(frame):
    length, = struct.unpack_from(">I", frame, position)
    position += 4
    records.append(frame[position:position + length])
    position += length
assert position == len(frame) and len(records) == 3
catalog, alpha, beta = records
root = Path(sys.argv[2])

def write(name, *records):
    wire = magic + b"".join(struct.pack(">I", len(record)) + record for record in records)
    (root / name).write_bytes(wire)

write("swapped.bin", catalog, beta, alpha)
crossed = json.loads(alpha)
crossed["transcript"]["title"] = "A mismatched title"
write("wrong-title.bin", catalog, json.dumps(crossed).encode(), beta)
assert b"beta only:" not in (root / "single.bin").read_bytes()
PYBUNDLE

reject() {
    local label=$1
    shift
    if "$@" >"$scratch/rejected.out" 2>/dev/null || [[ -s "$scratch/rejected.out" ]]; then
        printf 'Copied bundle accepted or disclosed output for %s.\n' "$label" >&2
        exit 1
    fi
}
reject 'a foreign thread' "$1" --copied-snapshot "$snapshot" \
    --project approved-fixture --bundle --thread alpha --thread foreign
reject 'a duplicate thread' "$1" --copied-snapshot "$snapshot" \
    --project approved-fixture --bundle --thread alpha --thread alpha
reject 'an empty approval roster' "$1" --copied-snapshot "$snapshot" \
    --project approved-fixture --bundle
reject 'more than four approvals' "$1" --copied-snapshot "$snapshot" \
    --project approved-fixture --bundle --thread alpha --thread beta --thread title-only --thread foreign --thread extra
reject 'a crossed project' "$2" --bundle --project-id unapproved-fixture --headless \
    --approved-thread-id alpha --approved-thread-id beta <"$bundle"
reject 'a smaller approved roster' "${bundle_view[@]}" --approved-thread-id alpha <"$bundle"
reject 'a reversed approved roster' "${bundle_view[@]}" \
    --approved-thread-id beta --approved-thread-id alpha <"$bundle"
reject 'duplicate viewer approvals' "${bundle_view[@]}" \
    --approved-thread-id alpha --approved-thread-id alpha <"$bundle"
reject 'a title-only substitute' "${bundle_view[@]}" \
    --approved-thread-id alpha --approved-thread-id title-only <"$bundle"
cp -- "$bundle" "$scratch/trailing.bin"
printf '\000' >>"$scratch/trailing.bin"
head -c -1 -- "$bundle" >"$scratch/truncated.bin"
for invalid in trailing.bin truncated.bin frame.json swapped.bin wrong-title.bin; do
    reject "$invalid" "${bundle_view[@]}" \
        --approved-thread-id alpha --approved-thread-id beta <"$scratch/$invalid"
done
[[ "$(sha256sum -- "$scratch/closed-copy.sqlite")" == "$before" ]]
for suffix in journal wal shm; do
    [[ ! -e "$scratch/closed-copy.sqlite-$suffix" ]]
done
printf '%s\n' "$receipt"
printf '%s\n' "$bundle_receipt"
