#!/usr/bin/env python3
"""Resolve the original web app's Tailwind utility classes to pixels and theme tokens.

The Rust/GPUI port has no browser available, so a UI spec writer cannot measure the
original in a devtools pane. This resolves the same numbers from source instead:
the scale comes from `apps/web/src/index.css` (Tailwind v4 `@theme` blocks), not
from Tailwind's stock defaults, because this repo overrides `--radius` and adds
four font sizes below `text-xs`.

Usage
    tw_px.py class "flex h-9 items-center gap-1.5 rounded-lg px-2 text-2xs"
    tw_px.py scan apps/web/src/components/Sidebar.tsx        # every class string in a file
    tw_px.py scan --resolve apps/web/src/components/Sidebar.tsx
    tw_px.py tokens                                           # dump the resolved scale

Verify the scale after an index.css change:
    tw_px.py check apps/web/src/index.css
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# --- scale -------------------------------------------------------------------
# Tailwind v4 default; apps/web/src/index.css does not override --spacing.
SPACING_REM = 0.25
ROOT_FONT_PX = 16.0

# index.css:1160 `--radius: 0.5rem` with the derived steps at index.css:303-308.
RADIUS_BASE_PX = 8.0
RADIUS = {
    "none": 0.0,
    "xs": 2.0,  # Tailwind stock; not derived from --radius
    "sm": RADIUS_BASE_PX - 4,
    "md": RADIUS_BASE_PX - 2,
    "lg": RADIUS_BASE_PX,
    "xl": RADIUS_BASE_PX + 4,
    "2xl": RADIUS_BASE_PX + 8,
    "3xl": RADIUS_BASE_PX + 12,
    "full": 9999.0,
}

# (font-size px, line-height px). The four smallest are this repo's own
# (index.css:193-200); the rest are Tailwind v4 stock.
TEXT = {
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

FRACTIONS = {
    "1/2": 50.0,
    "1/3": 33.333,
    "2/3": 66.667,
    "1/4": 25.0,
    "3/4": 75.0,
    "full": 100.0,
}

# Utilities whose value is a spacing-scale multiple.
SPACING_PREFIXES = (
    "p", "px", "py", "pt", "pr", "pb", "pl", "ps", "pe",
    "m", "mx", "my", "mt", "mr", "mb", "ml", "ms", "me",
    "gap", "gap-x", "gap-y",
    "w", "h", "size", "min-w", "min-h", "max-w", "max-h",
    "top", "right", "bottom", "left", "inset", "inset-x", "inset-y", "start", "end",
    "space-x", "space-y",
    "translate-x", "translate-y", "translate",
    "scroll-m", "scroll-p", "scroll-mt", "scroll-pt", "scroll-pb",
    "indent", "basis",
)

# Fixed-pixel utilities that do not follow the spacing scale.
FIXED_PX = {
    "border": 1.0, "border-0": 0.0, "border-2": 2.0, "border-4": 4.0, "border-8": 8.0,
    "border-t": 1.0, "border-r": 1.0, "border-b": 1.0, "border-l": 1.0,
    "border-x": 1.0, "border-y": 1.0,
    "ring": 3.0, "ring-0": 0.0, "ring-1": 1.0, "ring-2": 2.0, "ring-4": 4.0,
    "divide-x": 1.0, "divide-y": 1.0,
    "outline": 1.0, "outline-0": 0.0, "outline-1": 1.0, "outline-2": 2.0,
}

# Colour utilities resolve to a theme custom property, not a literal.
# These are the names index.css:1158-1275 defines for light and overrides under
# `@variant dark`. The value is the CSS variable a GPUI theme entry must mirror.
COLOR_ROOTS = {
    "background", "foreground", "card", "card-foreground", "popover",
    "popover-foreground", "primary", "primary-foreground", "secondary",
    "secondary-foreground", "muted", "muted-foreground", "accent",
    "accent-foreground", "destructive", "destructive-foreground", "border",
    "input", "ring", "error", "error-foreground", "error-surface", "warning",
    "warning-foreground", "warning-surface", "success", "success-foreground",
    "info", "info-foreground", "guest", "guest-foreground", "guest-surface",
    "update", "update-foreground", "sidebar", "sidebar-foreground",
    "sidebar-muted-foreground", "sidebar-border", "sidebar-accent",
    "sidebar-accent-foreground", "message-surface", "message-foreground",
    "message-action", "message-action-foreground", "code-background",
    "code-foreground", "terminal-background", "terminal-foreground",
    "toolbar-background", "toolbar-foreground", "toolbar-border",
    "placeholder", "secondary-label", "icon-muted", "surface-raised",
    "diff-addition", "diff-deletion", "diff-addition-foreground",
    "diff-deletion-foreground", "tool-error-icon",
}
COLOR_PREFIXES = ("bg-", "text-", "border-", "ring-", "fill-", "stroke-",
                  "from-", "to-", "via-", "divide-", "outline-", "shadow-",
                  "decoration-", "caret-", "accent-", "placeholder-")

VARIANT_RE = re.compile(r"^(.*?):([^:]+)$")


def px(rem: float) -> float:
    return rem * ROOT_FONT_PX


def fmt(value: float) -> str:
    return f"{value:g}px"


def spacing_value(raw: str) -> str | None:
    """`4` -> 16px, `1.5` -> 6px, `px` -> 1px, `[13px]` -> 13px, `1/2` -> 50%."""
    if raw == "px":
        return "1px"
    if raw == "auto":
        return "auto"
    if raw == "full":
        return "100%"
    if raw == "screen":
        return "100vw/100vh (axis-dependent)"
    if raw == "dvh":
        return "100dvh"
    if raw == "fit":
        return "fit-content"
    if raw == "min":
        return "min-content"
    if raw == "max":
        return "max-content"
    if raw in FRACTIONS:
        return f"{FRACTIONS[raw]:g}%"
    if raw.startswith("[") and raw.endswith("]"):
        return raw[1:-1].replace("_", " ")
    if raw.startswith("(") and raw.endswith(")"):
        return raw[1:-1]
    try:
        return fmt(px(float(raw) * SPACING_REM))
    except ValueError:
        return None


def resolve(cls: str) -> tuple[str, str]:
    """Return (kind, resolved) for one utility class, variants stripped."""
    variants = ""
    match = VARIANT_RE.match(cls)
    bare = cls
    if match and not cls.startswith("["):
        variants, bare = match.group(1), match.group(2)
    negative = bare.startswith("-")
    if negative:
        bare = bare[1:]

    def tag(kind: str, text: str) -> tuple[str, str]:
        if negative:
            text = text.replace(" = ", " = -", 1) if " = " in text else f"-{text}"
        if variants:
            text = f"{text}   [only when: {variants}]"
        return kind, text

    if bare in FIXED_PX:
        return tag("length", fmt(FIXED_PX[bare]))

    # text-<size> before text-<colour>: the size table wins on a collision.
    if bare.startswith("text-"):
        rest = bare[5:]
        if rest in TEXT:
            size, line = TEXT[rest]
            return tag("font-size", f"{fmt(size)} / line-height {fmt(line)}")
        if rest.startswith("[") and rest.endswith("]"):
            return tag("font-size", rest[1:-1].replace("_", " "))

    if bare.startswith("rounded"):
        rest = bare[len("rounded"):].lstrip("-")
        side = ""
        for candidate in ("t", "r", "b", "l", "tl", "tr", "br", "bl", "s", "e", "ss", "se", "es", "ee"):
            if rest == candidate or rest.startswith(candidate + "-"):
                side = f" ({candidate} corners only)"
                rest = rest[len(candidate):].lstrip("-")
                break
        key = rest or "lg"  # bare `rounded` is Tailwind's 0.25rem, but see note
        if not rest:
            return tag("radius", "4px (bare `rounded` stays Tailwind's 0.25rem)")
        if key in RADIUS:
            return tag("radius", fmt(RADIUS[key]) + side)
        if key.startswith("[") and key.endswith("]"):
            return tag("radius", key[1:-1].replace("_", " ") + side)

    for prefix in sorted(SPACING_PREFIXES, key=len, reverse=True):
        if bare.startswith(prefix + "-"):
            value = spacing_value(bare[len(prefix) + 1:])
            if value is not None:
                return tag("length", f"{prefix} = {value}")

    for prefix in COLOR_PREFIXES:
        if bare.startswith(prefix):
            rest = bare[len(prefix):]
            root = rest.split("/")[0]
            alpha = rest.split("/")[1] if "/" in rest else None
            if root in COLOR_ROOTS:
                text = f"var(--{root})"
                if alpha:
                    text += f" at {alpha}% alpha"
                return tag("theme colour", text)
            if re.match(r"^(zinc|neutral|slate|gray|red|blue|emerald|amber|fuchsia|white|black)", root):
                return tag("palette colour", f"Tailwind {root}" + (f" at {alpha}% alpha" if alpha else ""))

    return tag("unresolved", bare)


def resolve_list(classes: str) -> list[tuple[str, str, str]]:
    out = []
    for cls in classes.split():
        kind, text = resolve(cls)
        out.append((cls, kind, text))
    return out


CLASS_STRING_RE = re.compile(r'className=\{?["`]([^"`]+)["`]|["`]([a-z0-9][^"`\n]*?)["`]')


def scan(path: Path, do_resolve: bool) -> None:
    text = path.read_text(encoding="utf-8")
    seen: set[str] = set()
    for lineno, line in enumerate(text.splitlines(), 1):
        for match in re.finditer(r'"([^"\n]*)"|`([^`\n]*)`', line):
            value = match.group(1) or match.group(2) or ""
            if not value or value in seen:
                continue
            tokens = value.split()
            if len(tokens) < 1:
                continue
            hits = sum(1 for token in tokens if resolve(token)[0] != "unresolved")
            if hits == 0 or hits < len(tokens) / 2:
                continue
            seen.add(value)
            print(f"{path}:{lineno}: {value}")
            if do_resolve:
                for cls, kind, resolved in resolve_list(value):
                    print(f"    {cls:<28} {kind:<14} {resolved}")


def dump_tokens() -> None:
    print(f"root font size      {fmt(ROOT_FONT_PX)}")
    print(f"--spacing           {SPACING_REM}rem = {fmt(px(SPACING_REM))} per step")
    print(f"--radius            {fmt(RADIUS_BASE_PX)}")
    print("radii")
    for name, value in RADIUS.items():
        print(f"  rounded-{name:<6} {fmt(value)}")
    print("font sizes")
    for name, (size, line) in TEXT.items():
        print(f"  text-{name:<6} {fmt(size):>7} / {fmt(line)}")


def check(css_path: Path) -> int:
    """Fail if index.css no longer matches the scale baked in above."""
    text = css_path.read_text(encoding="utf-8")
    problems = []
    if "--spacing:" in text:
        problems.append("index.css now sets --spacing; SPACING_REM here assumes Tailwind's 0.25rem")
    radius = re.search(r"^\s*--radius:\s*([0-9.]+)rem", text, re.M)
    if not radius:
        problems.append("no `--radius: <n>rem` found in index.css")
    elif abs(px(float(radius.group(1))) - RADIUS_BASE_PX) > 0.01:
        problems.append(
            f"--radius is {radius.group(1)}rem = {fmt(px(float(radius.group(1))))}, "
            f"this tool assumes {fmt(RADIUS_BASE_PX)}"
        )
    for name, expected_rem in (("2xs", 0.6875), ("3xs", 0.625), ("4xs", 0.5), ("5xs", 0.4375)):
        found = re.search(rf"--text-{name}:\s*([0-9.]+)rem", text)
        if not found:
            problems.append(f"--text-{name} missing from index.css")
        elif abs(float(found.group(1)) - expected_rem) > 1e-6:
            problems.append(f"--text-{name} is {found.group(1)}rem, this tool assumes {expected_rem}rem")
    for problem in problems:
        print(f"MISMATCH {problem}", file=sys.stderr)
    if problems:
        return 1
    print("scale matches index.css")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    one = sub.add_parser("class", help="resolve a space-separated class list")
    one.add_argument("classes", nargs="+")
    scanner = sub.add_parser("scan", help="print the class strings in a file")
    scanner.add_argument("path")
    scanner.add_argument("--resolve", action="store_true")
    sub.add_parser("tokens", help="print the resolved scale")
    checker = sub.add_parser("check", help="verify the scale against index.css")
    checker.add_argument("css", nargs="?", default="apps/web/src/index.css")
    args = parser.parse_args()

    if args.command == "class":
        for cls, kind, resolved in resolve_list(" ".join(args.classes)):
            print(f"{cls:<28} {kind:<14} {resolved}")
        return 0
    if args.command == "scan":
        scan(Path(args.path), args.resolve)
        return 0
    if args.command == "tokens":
        dump_tokens()
        return 0
    return check(Path(args.css))


if __name__ == "__main__":
    raise SystemExit(main())
