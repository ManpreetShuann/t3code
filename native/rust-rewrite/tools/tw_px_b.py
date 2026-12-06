#!/usr/bin/env python3
"""Resolve the original web app's Tailwind classes to pixels and theme tokens.

The Rust/GPUI port has no browser available, so UI workers read the original
React source as text. This tool turns the Tailwind utilities found there into
the numbers a GPUI layout needs.

Scale read from apps/web/src/index.css (Tailwind v4 `@theme`):
  --spacing      0.25rem -> 4px   (so `p-3` is 12px, `gap-1.5` is 6px)
  --radius       0.5rem  -> 8px   (rounded-lg; sm 4, md 6, xl 12, 2xl 16, 3xl 20)
  --text-2xs     11px,  --text-3xs 10px,  --text-4xs 8px,  --text-5xs 7px
  root font size 16px

Usage:
  tw_px_b.py --class "flex h-12 items-center gap-3 border-b ps-5 pe-2"
  tw_px_b.py --file apps/web/src/components/settings/settingsLayout.tsx
  tw_px_b.py --file <path> --grep SettingsRow     # only class strings near a name
  tw_px_b.py --selftest

`--file` pulls every string that looks like a class list out of the file and
prints one resolved line per utility it understands, with the unknown ones
listed so nothing is silently dropped.
"""

from __future__ import annotations

import argparse
import re
import sys

ROOT_FONT_PX = 16.0
SPACING_PX = 4.0
RADIUS_PX = 8.0

# --- scales -----------------------------------------------------------------

TEXT_SIZES = {
    "5xs": (7.0, 7.0),
    "4xs": (8.0, 8.0),
    "3xs": (10.0, 14.0),
    "2xs": (11.0, 16.0),
    "xs": (12.0, 16.0),
    "sm": (14.0, 20.0),
    "base": (16.0, 24.0),
    "lg": (18.0, 28.0),
    "xl": (20.0, 28.0),
    "2xl": (24.0, 32.0),
    "3xl": (30.0, 36.0),
    "4xl": (36.0, 40.0),
    "5xl": (48.0, 48.0),
}

RADII = {
    "none": 0.0,
    "sm": RADIUS_PX - 4,
    "md": RADIUS_PX - 2,
    "lg": RADIUS_PX,
    "xl": RADIUS_PX + 4,
    "2xl": RADIUS_PX + 8,
    "3xl": RADIUS_PX + 12,
    "full": 9999.0,
}

# Tailwind's container scale, used by max-w-* / w-* / min-w-*.
CONTAINERS = {
    "3xs": 16.0,
    "2xs": 18.0,
    "xs": 20.0,
    "sm": 24.0,
    "md": 28.0,
    "lg": 32.0,
    "xl": 36.0,
    "2xl": 42.0,
    "3xl": 48.0,
    "4xl": 56.0,
    "5xl": 64.0,
    "6xl": 72.0,
    "7xl": 80.0,
}

FONT_WEIGHTS = {
    "thin": 100,
    "extralight": 200,
    "light": 300,
    "normal": 400,
    "medium": 500,
    "semibold": 600,
    "bold": 700,
    "extrabold": 800,
    "black": 900,
}

BORDER_WIDTHS = {"": 1.0, "0": 0.0, "2": 2.0, "4": 4.0, "8": 8.0}

# Utility prefix -> the CSS box edge it sets. Longest prefix wins, so order matters.
SPACING_PREFIXES = [
    ("px-", "padding inline"),
    ("py-", "padding block"),
    ("ps-", "padding inline-start"),
    ("pe-", "padding inline-end"),
    ("pt-", "padding-top"),
    ("pb-", "padding-bottom"),
    ("pl-", "padding-left"),
    ("pr-", "padding-right"),
    ("p-", "padding"),
    ("mx-", "margin inline"),
    ("my-", "margin block"),
    ("ms-", "margin inline-start"),
    ("me-", "margin inline-end"),
    ("mt-", "margin-top"),
    ("mb-", "margin-bottom"),
    ("ml-", "margin-left"),
    ("mr-", "margin-right"),
    ("m-", "margin"),
    ("gap-x-", "column gap"),
    ("gap-y-", "row gap"),
    ("gap-", "gap"),
    ("space-x-", "child margin inline"),
    ("space-y-", "child margin block"),
    ("size-", "width and height"),
    ("min-w-", "min-width"),
    ("min-h-", "min-height"),
    ("max-w-", "max-width"),
    ("max-h-", "max-height"),
    ("w-", "width"),
    ("h-", "height"),
    ("basis-", "flex-basis"),
    ("inset-x-", "inset inline"),
    ("inset-y-", "inset block"),
    ("inset-", "inset"),
    ("top-", "top"),
    ("bottom-", "bottom"),
    ("start-", "inset-inline-start"),
    ("end-", "inset-inline-end"),
    ("left-", "left"),
    ("right-", "right"),
    ("translate-x-", "translateX"),
    ("translate-y-", "translateY"),
    ("indent-", "text-indent"),
    ("scroll-mt-", "scroll-margin-top"),
]

NAMED_SIZES = {
    "full": "100%",
    "screen": "100vw/100vh",
    "min": "min-content",
    "max": "max-content",
    "fit": "fit-content",
    "auto": "auto",
    "dvh": "100dvh",
    "svh": "100svh",
    "lvh": "100lvh",
    "none": "none",
    "px": "1px",
    "0": "0px",
}

# Colour utilities carry a theme token, not a literal. These are the prefixes
# whose value after the dash is a token name from index.css `@theme inline`.
COLOR_PREFIXES = (
    "bg-",
    "text-",
    "border-",
    "border-t-",
    "border-b-",
    "border-s-",
    "border-e-",
    "divide-",
    "ring-",
    "outline-",
    "fill-",
    "stroke-",
    "shadow-",
    "from-",
    "to-",
    "via-",
    "decoration-",
    "placeholder-",
    "caret-",
    "accent-",
)

VARIANT_RE = re.compile(r"^(?P<variants>(?:[^:\[\]]+:)*)(?P<base>.*)$")
FRACTION_RE = re.compile(r"^(\d+)/(\d+)$")
NUMBER_RE = re.compile(r"^\d+(?:\.\d+)?$")
ARBITRARY_RE = re.compile(r"^\[(?P<value>.*)\]$")


def _fmt(px: float) -> str:
    return f"{px:g}px"


def _spacing(value: str) -> str | None:
    """`3` -> 12px, `1.5` -> 6px, `px` -> 1px, `1/2` -> 50%, `[13px]` -> 13px."""
    if value in NAMED_SIZES:
        return NAMED_SIZES[value]
    arbitrary = ARBITRARY_RE.match(value)
    if arbitrary:
        return _arbitrary_value(arbitrary.group("value"))
    fraction = FRACTION_RE.match(value)
    if fraction:
        num, den = int(fraction.group(1)), int(fraction.group(2))
        return f"{num / den * 100:g}%"
    if NUMBER_RE.match(value):
        return _fmt(float(value) * SPACING_PX)
    return None


def _arbitrary_value(raw: str) -> str:
    raw = raw.replace("_", " ")
    rem = re.fullmatch(r"(-?\d+(?:\.\d+)?)rem", raw)
    if rem:
        return _fmt(float(rem.group(1)) * ROOT_FONT_PX)
    return raw


def _container(value: str) -> str | None:
    if value in CONTAINERS:
        return _fmt(CONTAINERS[value] * ROOT_FONT_PX)
    return None


def resolve_one(token: str) -> tuple[str, str] | None:
    """Return (kind, resolved) for one utility, or None when it is not sized."""
    match = VARIANT_RE.match(token)
    if not match:
        return None
    variants = match.group("variants")
    base = match.group("base")
    prefix = f"[{variants[:-1]}] " if variants else ""
    negative = base.startswith("-")
    if negative:
        base = base[1:]

    if base.startswith("text-"):
        value = base[len("text-") :]
        if value in TEXT_SIZES:
            size, line = TEXT_SIZES[value]
            return ("font-size", f"{prefix}{_fmt(size)} / line-height {_fmt(line)}")
        arbitrary = ARBITRARY_RE.match(value)
        if arbitrary:
            return ("font-size", f"{prefix}{_arbitrary_value(arbitrary.group('value'))}")

    if base.startswith("rounded"):
        rest = base[len("rounded") :]
        corner = ""
        if rest.startswith("-"):
            rest = rest[1:]
            for side in ("t", "b", "s", "e", "l", "r", "tl", "tr", "bl", "br", "ss", "se"):
                if rest == side or rest.startswith(side + "-"):
                    corner = f" ({side} corners)"
                    rest = rest[len(side) :].lstrip("-")
                    break
        key = rest or "lg"
        if key in RADII:
            return ("radius", f"{prefix}{_fmt(RADII[key])}{corner}")
        arbitrary = ARBITRARY_RE.match(key)
        if arbitrary:
            return ("radius", f"{prefix}{_arbitrary_value(arbitrary.group('value'))}{corner}")

    if base.startswith("font-") and base[len("font-") :] in FONT_WEIGHTS:
        return ("font-weight", f"{prefix}{FONT_WEIGHTS[base[len('font-'):]]}")

    if base.startswith("border"):
        rest = base[len("border") :].lstrip("-")
        for side in ("t", "b", "s", "e", "l", "r", "x", "y"):
            if rest == side or rest.startswith(side + "-"):
                rest = rest[len(side) :].lstrip("-")
                break
        if rest in BORDER_WIDTHS:
            return ("border-width", f"{prefix}{_fmt(BORDER_WIDTHS[rest])}")

    for utility, edge in SPACING_PREFIXES:
        if base.startswith(utility):
            value = base[len(utility) :]
            if utility in ("max-w-", "min-w-", "w-", "max-h-", "min-h-", "h-", "basis-"):
                container = _container(value)
                if container:
                    return (edge, f"{prefix}{'-' if negative else ''}{container}")
            resolved = _spacing(value)
            if resolved:
                return (edge, f"{prefix}{'-' if negative else ''}{resolved}")
            return None

    for color in COLOR_PREFIXES:
        if base.startswith(color):
            value = base[len(color) :]
            token_name, _, alpha = value.partition("/")
            if not token_name:
                return None
            suffix = f" at {alpha}% alpha" if alpha else ""
            return ("token", f"{prefix}{color.rstrip('-')} -> --{token_name}{suffix}")

    return None


def resolve_classes(classes: str) -> tuple[list[tuple[str, str, str]], list[str]]:
    resolved: list[tuple[str, str, str]] = []
    unknown: list[str] = []
    for token in classes.split():
        hit = resolve_one(token)
        if hit:
            resolved.append((token, hit[0], hit[1]))
        else:
            unknown.append(token)
    return resolved, unknown


CLASS_STRING_RE = re.compile(r'"([^"\n]{4,400})"')
LOOKS_LIKE_CLASSES = re.compile(
    r"^[a-z0-9@\[\]\(\)/:_.,%&>*#+~\-\s!]+$",
)


def file_class_strings(path: str, grep: str | None) -> list[tuple[int, str]]:
    out: list[tuple[int, str]] = []
    with open(path, encoding="utf-8") as handle:
        lines = handle.readlines()
    region = range(len(lines))
    if grep:
        anchors = [index for index, line in enumerate(lines) if grep in line]
        if not anchors:
            return []
        region = range(max(0, anchors[0]), min(len(lines), anchors[-1] + 200))
    for index in region:
        for candidate in CLASS_STRING_RE.findall(lines[index]):
            if not LOOKS_LIKE_CLASSES.match(candidate):
                continue
            tokens = candidate.split()
            if len(tokens) < 2 and "-" not in candidate:
                continue
            resolved, _ = resolve_classes(candidate)
            if resolved:
                out.append((index + 1, candidate))
    return out


def selftest() -> int:
    cases = {
        "p-3": ("padding", "12px"),
        "gap-1.5": ("gap", "6px"),
        "h-12": ("height", "48px"),
        "w-60": ("width", "240px"),
        "size-3.5": ("width and height", "14px"),
        "min-h-7": ("min-height", "28px"),
        "max-w-4xl": ("max-width", "896px"),
        "text-2xs": ("font-size", "11px / line-height 16px"),
        "text-sm": ("font-size", "14px / line-height 20px"),
        "rounded-xl": ("radius", "12px"),
        "rounded-md": ("radius", "6px"),
        "border-b": ("border-width", "1px"),
        "font-semibold": ("font-weight", "600"),
        "text-[13px]": ("font-size", "13px"),
        "w-1/2": ("width", "50%"),
        "bg-card/40": ("token", "bg -> --card at 40% alpha"),
        "text-muted-foreground": ("token", "text -> --muted-foreground"),
        "sm:px-4": ("padding inline", "[sm] 16px"),
        "pe-2": ("padding inline-end", "8px"),
    }
    failures = 0
    for token, expected in cases.items():
        actual = resolve_one(token)
        if actual != expected:
            print(f"FAIL {token}: expected {expected}, got {actual}")
            failures += 1
    print(f"{len(cases) - failures}/{len(cases)} cases pass")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--class", dest="classes", help="a class list to resolve")
    parser.add_argument("--file", help="a .tsx/.ts file whose class strings to resolve")
    parser.add_argument("--grep", help="with --file, only strings near this name")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()

    if args.selftest:
        return selftest()

    if args.classes:
        resolved, unknown = resolve_classes(args.classes)
        for token, kind, value in resolved:
            print(f"{token:32} {kind:22} {value}")
        if unknown:
            print(f"\nnot sized (layout/behaviour only): {' '.join(unknown)}")
        return 0

    if args.file:
        strings = file_class_strings(args.file, args.grep)
        if not strings:
            print("no class strings found")
            return 0
        for line, candidate in strings:
            print(f"\n{args.file}:{line}\n  {candidate}")
            resolved, _ = resolve_classes(candidate)
            for token, kind, value in resolved:
                print(f"    {token:30} {kind:22} {value}")
        return 0

    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
