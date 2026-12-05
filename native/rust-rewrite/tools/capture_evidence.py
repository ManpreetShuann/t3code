"""Record independent launch-scene captures and assemble scored evidence."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
from tempfile import NamedTemporaryFile

import score_capture_manifest as scorer

FIXTURE = "scripts/fixtures/desktop-launch/statev2.sqlite"
EXPORT = "native/rust-rewrite/server/fixtures/launch-thread.json"


def read_json(path):
    with path.open("rb") as stream:
        data = stream.read(scorer.MAX_MANIFEST_BYTES + 1)
    if len(data) > scorer.MAX_MANIFEST_BYTES:
        raise ValueError(f"{path.name}: JSON exceeds evidence limit")
    return json.loads(data, object_pairs_hook=scorer.unique_keys)


def git(root, *args):
    result = subprocess.run(
        ["git", "--no-optional-locks", "-C", str(root), *args],
        capture_output=True, text=True, timeout=20,
    )
    if result.returncode:
        raise ValueError(f"checkout Git command failed: {args[0]}")
    return result.stdout.strip()


def checkout_details(path, side):
    root = Path(git(path, "rev-parse", "--show-toplevel"))
    commit = git(root, "rev-parse", "HEAD")
    if git(root, "status", "--porcelain=v1", "--untracked-files=no"):
        raise ValueError("capture checkout has tracked changes; use a clean build commit")
    if (commit == scorer.ORIGINAL_REF) != (side == "original"):
        raise ValueError("original must use pinned Electron commit; native a distinct commit")
    git(root, "ls-files", "--error-unmatch", FIXTURE)
    with (root / FIXTURE).open("rb") as stream:
        fixture_hash = hashlib.file_digest(stream, "sha256").hexdigest()
    if fixture_hash != scorer.LAUNCH_FIXTURE:
        raise ValueError("checkout lacks the pinned synthetic SQLite fixture")
    if side == "native":
        git(root, "ls-files", "--error-unmatch", EXPORT)
        export = read_json(root / EXPORT)
        if not isinstance(export, dict) or export.get("sourceSha256") != fixture_hash:
            raise ValueError("Rust fixture export does not identify the pinned SQLite source")
    return commit, fixture_hash


def format_json(value):
    return json.dumps(value, indent=2) + "\n"


def write_new(path, body):
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(body)


def record(side, checkout, image, environment, out):
    root = out.parent.resolve()
    image = image.resolve()
    if not image.is_relative_to(root) or not image.is_file():
        raise ValueError("capture file must be inside the receipt directory")
    settings = scorer.environment(read_json(environment), "environment")
    commit, fixture_hash = checkout_details(checkout, side)
    with image.open("rb") as stream:
        raw = stream.read(scorer.MAX_PNG_BYTES + 1)
    if len(raw) > scorer.MAX_PNG_BYTES:
        raise ValueError("PNG exceeds evidence limit")
    capture = {
        "path": image.relative_to(root).as_posix(),
        "sha256": hashlib.sha256(raw).hexdigest(),
        "commit": commit,
        "fixtureSha256": fixture_hash,
        "environment": settings,
    }
    scorer.capture_bytes(root, capture, side)
    write_new(out, format_json({
        "version": 1, "side": side, "scene": scorer.LAUNCH_SCENE, "capture": capture,
    }))


def receipt(path, side, root):
    if path.resolve().parent != root:
        raise ValueError("receipts, captures and manifest must share an evidence directory")
    entry = scorer.object_keys(read_json(path), "version side scene capture", side)
    if (type(entry["version"]) is not int or entry["version"] != 1
            or entry["side"] != side or entry["scene"] != scorer.LAUNCH_SCENE):
        raise ValueError(f"expected the {side} receipt for the pinned launch scene")
    return scorer.capture_metadata(entry["capture"], side)


def pair(original, native, masks, out):
    if out.exists():
        raise FileExistsError(f"will not overwrite {out}")
    root = out.parent.resolve()
    body = format_json({
        "version": 1,
        "scene": scorer.LAUNCH_SCENE,
        "original": receipt(original, "original", root),
        "native": receipt(native, "native", root),
        "masks": scorer.mask_records(read_json(masks)) if masks else [],
    })
    with NamedTemporaryFile(mode="w+", dir=root, encoding="utf-8", newline="\n") as staged:
        staged.write(body)
        staged.flush()
        report = scorer.score(Path(staged.name))
        write_new(out, body)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    rec = commands.add_parser("record", help="record one PNG, revision and display settings")
    rec.add_argument("--side", required=True, choices=["original", "native"])
    for key in ("checkout", "image", "environment", "out"):
        rec.add_argument(f"--{key}", required=True, type=Path)
    assemble = commands.add_parser("pair", help="validate and score two recorded captures")
    for key in ("original", "native", "out"):
        assemble.add_argument(f"--{key}", required=True, type=Path)
    assemble.add_argument("--masks", type=Path)
    args = vars(parser.parse_args())
    try:
        if args.pop("action") == "record":
            record(**args)
            return 0
        report = pair(**args)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2))
    return 0 if report["visualScore"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
