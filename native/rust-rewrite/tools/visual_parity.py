"""Score an original/native screenshot pair using fixed, local RGB SSIM."""
import argparse
import json
from pathlib import Path

import numpy as np
from PIL import Image

TILE = 16
THRESHOLD = 0.95
C1, C2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
MAX_PIXELS = 4096 * 2304


def load_png(path):
    with Image.open(path) as image:
        if image.format != "PNG" or image.mode != "RGB":
            raise ValueError(f"{path}: expected opaque RGB PNG (convert without resizing)")
        if image.width * image.height > MAX_PIXELS:
            raise ValueError(f"{path}: capture exceeds the maximum screenshot size")
        if "transparency" in image.info:
            raise ValueError(f"{path}: expected opaque RGB PNG without transparency")
        if image.info.get("icc_profile"):
            raise ValueError(f"{path}: normalize the capture to untagged sRGB first")
        return np.asarray(image)


def compare(original, native, masks=()):
    if original.shape != native.shape:
        raise ValueError("screenshot dimensions differ; do not resize to match")
    height, width, channels = original.shape
    if channels != 3 or min(height, width) < TILE:
        raise ValueError("expected RGB screenshots at least 16×16")
    keep = np.ones((height, width), dtype=bool)
    for x, y, w, h in masks:
        if min(x, y) < 0 or min(w, h) < 1 or x + w > width or y + h > height:
            raise ValueError("mask falls outside the image")
        keep[y:y+h, x:x+w] = False
    omitted = int(keep.size - keep.sum())
    if omitted / keep.size > 0.01:
        raise ValueError("masks can cover at most 1% of the screenshot")

    total = 0.0
    worst = None
    for y in range(0, height, TILE):
        for x in range(0, width, TILE):
            tile = np.s_[y:y+TILE, x:x+TILE]
            included = keep[tile]
            pixels = int(included.sum())
            if not pixels:
                continue
            a = original[tile][included].astype(np.float64)
            b = native[tile][included].astype(np.float64)
            m, n = a.mean(axis=0), b.mean(axis=0)
            da, db = a - m, b - n
            va, vb = (da**2).mean(axis=0), (db**2).mean(axis=0)
            cov = (da * db).mean(axis=0)
            rgb = ((2*m*n+C1)*(2*cov+C2))/((m*m+n*n+C1)*(va+vb+C2))
            score = float(rgb.mean())
            total += pixels * score
            if worst is None or score < worst["ssim"]:
                worst = {"x": x, "y": y, "ssim": score}
    score = total / (keep.size - omitted)
    return {
        "width": width,
        "height": height,
        "metric": "rgb-tiled-ssim-v1",
        "ssim": score,
        "threshold": THRESHOLD,
        "pass": score >= THRESHOLD,
        "masked_pixels": omitted,
        "worst_tile": worst,
    }


def rectangle(value):
    try:
        values = [int(part) for part in value.split(",")]
        if len(values) != 4:
            raise ValueError
        return values
    except ValueError as error:
        raise argparse.ArgumentTypeError("use x,y,width,height") from error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("original", type=Path)
    parser.add_argument("native", type=Path)
    parser.add_argument("--mask", action="append", type=rectangle, default=[])
    args = parser.parse_args()
    try:
        result = compare(load_png(args.original), load_png(args.native), args.mask)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
