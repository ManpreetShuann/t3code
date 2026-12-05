"""Validate recorded screenshot evidence, then score a matched capture pair."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import re

from PIL import Image

from visual_parity import compare, load_png

ORIGINAL_REF = "02d727552763da9f5440b9c96271f8152dae2454"
LAUNCH_SCENE = "launch-thread-populated"
LAUNCH_FIXTURE = "e65f15f89a847a264cf4366cd7bcdc31cef1d5fbfd07707ed497cc0f045357b5"
MAX_PNG_BYTES = 32 * 1024 * 1024
MAX_MANIFEST_BYTES = 64 * 1024


def object_keys(value, keys, name):
    if not isinstance(value, dict) or set(value) != set(keys.split()):
        raise ValueError(f"{name}: expected keys {keys}")
    return value


def text(value, name):
    if not isinstance(value, str) or not value.strip() or value.strip() != value:
        raise ValueError(f"{name}: expected nonempty text without surrounding whitespace")
    return value


def hex_id(value, count, name):
    if not isinstance(value, str) or not re.fullmatch(rf"[0-9a-f]{{{count}}}", value):
        raise ValueError(f"{name}: expected {count} lowercase hex digits")
    return value


def dimensions(value, name):
    if not isinstance(value, list) or len(value) != 2:
        raise ValueError(f"{name}: expected [width, height]")
    if any(type(dimension) is not int or dimension < 16 for dimension in value):
        raise ValueError(f"{name}: expected dimensions of at least 16 pixels")


def environment(value, name):
    keys = "platform displayServer theme fonts displayScalePercent zoomPercent sizePixels frame"
    details = object_keys(value, keys, name)
    for field in ("platform", "displayServer", "theme"):
        text(details[field], f"{name}.{field}")
    if details["frame"] not in ("whole-window", "client-area"):
        raise ValueError(f"{name}.frame: expected whole-window or client-area")
    if not isinstance(details["fonts"], list) or not details["fonts"]:
        raise ValueError(f"{name}.fonts: expected a list of font names and versions")
    for font in details["fonts"]:
        text(font, f"{name}.fonts")
    for field in ("displayScalePercent", "zoomPercent"):
        percent = details[field]
        if type(percent) is not int or not 1 <= percent <= 1000:
            raise ValueError(f"{name}.{field}: expected a positive integer percent")
    dimensions(details["sizePixels"], f"{name}.sizePixels")
    return details


def capture_metadata(value, name):
    keys = "path sha256 commit fixtureSha256 environment"
    capture = object_keys(value, keys, name)
    text(capture["path"], f"{name}.path")
    hex_id(capture["sha256"], 64, f"{name}.sha256")
    hex_id(capture["commit"], 40, f"{name}.commit")
    hex_id(capture["fixtureSha256"], 64, f"{name}.fixtureSha256")
    environment(capture["environment"], f"{name}.environment")
    return capture


def capture_bytes(root, capture, name):
    relative = Path(capture["path"])
    path = (root / relative).resolve()
    if relative.is_absolute() or not path.is_relative_to(root) or not path.is_file():
        raise ValueError(f"{name}.path: expected a regular file inside the manifest directory")
    with path.open("rb") as image:
        raw = image.read(MAX_PNG_BYTES + 1)
    if len(raw) > MAX_PNG_BYTES:
        raise ValueError(f"{name}: PNG exceeds the maximum file size")
    if hashlib.sha256(raw).hexdigest() != capture["sha256"]:
        raise ValueError(f"{name}: PNG SHA-256 does not match the manifest")
    try:
        array = load_png(io.BytesIO(raw))
    except (Image.DecompressionBombError, OSError, ValueError) as error:
        raise ValueError(f"{name}: invalid PNG: {error}") from error
    if [array.shape[1], array.shape[0]] != capture["environment"]["sizePixels"]:
        raise ValueError(f"{name}: screenshot dimensions do not match the manifest")
    return path, array


def mask_records(value):
    if not isinstance(value, list) or len(value) > 32:
        raise ValueError("masks: expected a list of at most 32 rectangles")
    for mask in value:
        object_keys(mask, "rectangle reason", "mask")
        rectangle = mask["rectangle"]
        if not isinstance(rectangle, list) or len(rectangle) != 4 or any(type(v) is not int for v in rectangle):
            raise ValueError("masks: expected integer [x, y, width, height]")
        text(mask["reason"], "mask.reason")
    return value


def unique_keys(pairs):
    value = {}
    for key, detail in pairs:
        if key in value:
            raise ValueError(f"manifest contains a duplicate key: {key}")
        value[key] = detail
    return value


def score(manifest_path):
    with manifest_path.open("rb") as manifest:
        raw = manifest.read(MAX_MANIFEST_BYTES + 1)
    if len(raw) > MAX_MANIFEST_BYTES:
        raise ValueError("manifest exceeds the maximum file size")
    manifest = object_keys(
        json.loads(raw, object_pairs_hook=unique_keys),
        "version scene original native masks",
        "manifest",
    )
    if type(manifest["version"]) is not int or manifest["version"] != 1:
        raise ValueError("unsupported manifest version")
    scene = text(manifest["scene"], "scene")
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,79}", scene):
        raise ValueError("scene: expected a lowercase capture-state ID")
    original = capture_metadata(manifest["original"], "original")
    native = capture_metadata(manifest["native"], "native")
    if original["commit"] != ORIGINAL_REF or native["commit"] == ORIGINAL_REF:
        raise ValueError("original must use the pinned original commit and native a different commit")
    if original["fixtureSha256"] != native["fixtureSha256"]:
        raise ValueError("fixture hashes differ")
    if scene == LAUNCH_SCENE and original["fixtureSha256"] != LAUNCH_FIXTURE:
        raise ValueError("launch scene fixture must match the original checked-in SQLite fixture")
    if original["environment"] != native["environment"]:
        raise ValueError("capture environments differ")
    masks = mask_records(manifest["masks"])
    root = manifest_path.resolve().parent
    original_path, original_img = capture_bytes(root, original, "original")
    native_path, native_img = capture_bytes(root, native, "native")
    if original_path.samefile(native_path):
        raise ValueError("original and native must be separate capture files")

    result = compare(original_img, native_img, [mask["rectangle"] for mask in masks])
    return {
        "evidence": manifest,
        "manifestSha256": hashlib.sha256(raw).hexdigest(),
        "visualScore": result,
        "humanReview": "required",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    args = parser.parse_args()
    try:
        result = score(args.manifest)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return 0 if result["visualScore"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
