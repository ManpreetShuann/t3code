#!/usr/bin/env python3
"""Resolve the original web theme tokens into the sRGB values desktop/src/app/theme.rs ships.

The original declares its tokens as oklch palette entries and color-mix()
expressions in apps/web/src/index.css. GPUI needs literal colors, so this
script does what the browser does once, offline, and prints the Rust literals.

    python3 tools/theme_tokens.py            # the token table
    python3 tools/theme_tokens.py --rust     # ready to paste into theme.rs
    python3 tools/theme_tokens.py --check    # does theme.rs still say this?

Sources (read them before changing a value here):
  apps/web/src/index.css        :root, :root @variant dark, [data-app-sidebar]
  node_modules/tailwindcss/theme.css   the oklch palette entries quoted below
  apps/web/src/appearanceFonts.ts      the default font stacks
Contrast tokens (--contrast-foreground and friends) are identity at the
default --appearance-contrast-base: 100% / --appearance-contrast-boost: 0%,
so the plain token is what paints.
"""

from __future__ import annotations

import pathlib
import sys

# Tailwind 4.3.3 theme.css, only the entries index.css names.
PALETTE = {
    "white": (1.0, 0.0, 0.0),
    "red-400": (0.704, 0.191, 22.216),
    "red-500": (0.637, 0.237, 25.331),
    "red-700": (0.505, 0.213, 27.518),
    "amber-400": (0.828, 0.189, 84.429),
    "amber-500": (0.769, 0.188, 70.08),
    "amber-700": (0.555, 0.163, 48.998),
    "emerald-400": (0.765, 0.177, 163.223),
    "emerald-500": (0.696, 0.17, 162.48),
    "emerald-700": (0.508, 0.118, 165.612),
    "blue-400": (0.707, 0.165, 254.624),
    "blue-500": (0.623, 0.214, 259.815),
    "blue-700": (0.488, 0.243, 264.376),
    "zinc-25": (0.992, 0.0, 0.0),
    "zinc-50": (0.985, 0.0, 0.0),
    "zinc-100": (0.967, 0.001, 286.375),
    "zinc-200": (0.92, 0.004, 286.32),
    "zinc-300": (0.871, 0.006, 286.286),
    "zinc-500": (0.552, 0.016, 285.938),
    "zinc-800": (0.274, 0.006, 286.033),
    "zinc-900": (0.21, 0.006, 285.885),
    "neutral-100": (0.97, 0.0, 0.0),
    "neutral-400": (0.708, 0.0, 0.0),
    "neutral-950": (0.145, 0.0, 0.0),
    # index.css declares these two directly.
    "primary-light": (0.488, 0.217, 264.0),
    "primary-dark": (0.571, 0.21, 264.0),
}


def srgb_channel(linear: float) -> float:
    if linear <= 0.0031308:
        return 12.92 * linear
    return 1.055 * (linear ** (1 / 2.4)) - 0.055


def oklch(name: str) -> tuple[float, float, float, float]:
    """One palette entry as linear-light sRGB plus alpha, via OKLab."""
    import math

    lightness, chroma, hue = PALETTE[name]
    a = chroma * math.cos(math.radians(hue))
    b = chroma * math.sin(math.radians(hue))
    l_ = lightness + 0.3963377774 * a + 0.2158037573 * b
    m_ = lightness - 0.1055613458 * a - 0.0638541728 * b
    s_ = lightness - 0.0894841775 * a - 1.2914855480 * b
    l, m, s = l_**3, m_**3, s_**3
    red = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s
    green = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s
    blue = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    return (
        min(1.0, max(0.0, srgb_channel(red))),
        min(1.0, max(0.0, srgb_channel(green))),
        min(1.0, max(0.0, srgb_channel(blue))),
        1.0,
    )


Color = tuple[float, float, float, float]


def hexcolor(value: str, alpha: float = 1.0) -> Color:
    raw = value.lstrip("#")
    if len(raw) == 3:
        raw = "".join(ch * 2 for ch in raw)
    return (
        int(raw[0:2], 16) / 255,
        int(raw[2:4], 16) / 255,
        int(raw[4:6], 16) / 255,
        alpha,
    )


TRANSPARENT: Color = (0.0, 0.0, 0.0, 0.0)


def mix(first: Color, share: float, second: Color) -> Color:
    """CSS color-mix(in srgb, first <share>, second), premultiplied as CSS does."""
    rest = 1.0 - share
    alpha = first[3] * share + second[3] * rest
    if alpha == 0.0:
        return TRANSPARENT
    channels = tuple(
        (first[index] * first[3] * share + second[index] * second[3] * rest) / alpha
        for index in range(3)
    )
    return (channels[0], channels[1], channels[2], alpha)


def alpha(color: Color, share: float) -> Color:
    """CSS --alpha(var(--x) / <share>)."""
    return (color[0], color[1], color[2], share)


def byte(channel: float) -> int:
    return min(255, max(0, round(channel * 255)))


def literal(color: Color) -> str:
    red, green, blue, opacity = (byte(color[0]), byte(color[1]), byte(color[2]), byte(color[3]))
    if opacity == 255:
        return f"0x{red:02x}{green:02x}{blue:02x}ff"
    return f"0x{red:02x}{green:02x}{blue:02x}{opacity:02x}"


def tokens(dark: bool) -> dict[str, Color]:
    white = oklch("white")
    if dark:
        background = hexcolor("#000")
        foreground = oklch("neutral-100")
        card = mix(oklch("neutral-950"), 0.97, white)
        muted = alpha(white, 0.03)
        muted_foreground = oklch("neutral-400")
        accent = alpha(white, 0.04)
        border = alpha(white, 0.08)
        error = mix(oklch("red-500"), 0.90, white)
        primary = oklch("primary-dark")
        table = {
            "background": background,
            "foreground": foreground,
            "card": card,
            "card_foreground": foreground,
            "popover": card,
            "popover_foreground": foreground,
            "surface_raised": card,
            "primary": primary,
            "primary_foreground": white,
            "secondary": alpha(white, 0.03),
            "secondary_foreground": foreground,
            "muted": muted,
            "muted_foreground": muted_foreground,
            "accent": accent,
            "accent_foreground": foreground,
            "border": border,
            "input": alpha(white, 0.11),
            "ring": primary,
            "error": error,
            "error_foreground": oklch("red-400"),
            "error_surface": mix(error, 0.16, TRANSPARENT),
            "success": oklch("emerald-500"),
            "success_foreground": oklch("emerald-400"),
            "warning": oklch("amber-500"),
            "warning_foreground": oklch("amber-400"),
            "warning_surface": mix(oklch("amber-500"), 0.16, TRANSPARENT),
            "info": oklch("blue-500"),
            "info_foreground": oklch("blue-400"),
            "message_surface": mix(oklch("neutral-950"), 0.92, white),
            "code_background": mix(card, 0.90, background),
            # [data-app-sidebar] @variant dark overrides the :root sidebar tones.
            "sidebar": hexcolor("#000"),
            "sidebar_foreground": hexcolor("#f1f3f7"),
            "sidebar_muted_foreground": hexcolor("#a3a3a3"),
            "sidebar_control_surface": hexcolor("#0a0a0a"),
            "sidebar_row_hover": mix(hexcolor("#f1f3f7"), 0.08, TRANSPARENT),
            "sidebar_row_active": mix(hexcolor("#f1f3f7"), 0.11, TRANSPARENT),
            "sidebar_row_selected": mix(hexcolor("#f1f3f7"), 0.07, TRANSPARENT),
            "sidebar_border": alpha(white, 0.08),
            "secondary_label": hexcolor("#8f8f8f"),
        }
    else:
        background = oklch("zinc-25")
        foreground = oklch("zinc-900")
        card = white
        muted_foreground = oklch("zinc-500")
        primary = oklch("primary-light")
        error = oklch("red-500")
        sidebar = oklch("zinc-50")
        table = {
            "background": background,
            "foreground": foreground,
            "card": card,
            "card_foreground": oklch("zinc-900"),
            "popover": white,
            "popover_foreground": oklch("zinc-900"),
            "surface_raised": mix(card, 0.20, TRANSPARENT),
            "primary": primary,
            "primary_foreground": white,
            "secondary": oklch("zinc-50"),
            "secondary_foreground": oklch("zinc-800"),
            "muted": oklch("zinc-50"),
            "muted_foreground": muted_foreground,
            "accent": oklch("zinc-100"),
            "accent_foreground": oklch("zinc-900"),
            "border": oklch("zinc-200"),
            "input": oklch("zinc-300"),
            "ring": primary,
            "error": error,
            "error_foreground": oklch("red-700"),
            "error_surface": mix(error, 0.08, TRANSPARENT),
            "success": oklch("emerald-500"),
            "success_foreground": oklch("emerald-700"),
            "warning": oklch("amber-500"),
            "warning_foreground": oklch("amber-700"),
            "warning_surface": mix(oklch("amber-500"), 0.08, TRANSPARENT),
            "info": oklch("blue-500"),
            "info_foreground": oklch("blue-700"),
            "message_surface": mix(oklch("zinc-200"), 0.55, oklch("zinc-100")),
            "code_background": mix(card, 0.90, background),
            "sidebar": sidebar,
            "sidebar_foreground": foreground,
            "sidebar_muted_foreground": muted_foreground,
            "sidebar_control_surface": oklch("zinc-100"),
            "sidebar_row_hover": oklch("zinc-25"),
            "sidebar_row_active": white,
            "sidebar_row_selected": white,
            "sidebar_border": oklch("zinc-200"),
            "secondary_label": muted_foreground,
        }
    table["code_foreground"] = table["foreground"]
    table["message_foreground"] = table["foreground"]
    table["placeholder"] = table["muted_foreground"]
    table["icon_muted"] = table["muted_foreground"]
    # index.css --sidebar-icon-color.
    table["sidebar_icon"] = mix(table["sidebar_muted_foreground"], 0.85, table["sidebar"])
    return table


ORDER = [
    "background",
    "foreground",
    "card",
    "card_foreground",
    "popover",
    "popover_foreground",
    "surface_raised",
    "primary",
    "primary_foreground",
    "secondary",
    "secondary_foreground",
    "muted",
    "muted_foreground",
    "secondary_label",
    "placeholder",
    "icon_muted",
    "accent",
    "accent_foreground",
    "border",
    "input",
    "ring",
    "error",
    "error_foreground",
    "error_surface",
    "success",
    "success_foreground",
    "warning",
    "warning_foreground",
    "warning_surface",
    "info",
    "info_foreground",
    "message_surface",
    "message_foreground",
    "code_background",
    "code_foreground",
    "sidebar",
    "sidebar_foreground",
    "sidebar_muted_foreground",
    "sidebar_control_surface",
    "sidebar_row_hover",
    "sidebar_row_active",
    "sidebar_row_selected",
    "sidebar_border",
    "sidebar_icon",
]


THEME_RS = "desktop/src/app/theme.rs"


def rust_table(name: str, table: dict[str, int]) -> str:
    """The exact text theme.rs carries for one table."""
    rows = "".join(f"    {token}: {literal(table[token])},\n" for token in ORDER)
    return f"pub(crate) const {name}: Theme = Theme {{\n{rows}}};\n"


def check(tables: list[tuple[str, dict[str, int]]]) -> int:
    """Fail when theme.rs has drifted from what index.css now resolves to."""
    source = pathlib.Path(__file__).resolve().parent.parent / THEME_RS
    try:
        shipped = source.read_text(encoding="utf-8")
    except OSError as error:
        print(f"could not read {THEME_RS}: {error}", file=sys.stderr)
        return 1
    drifted = [name for name, table in tables if rust_table(name, table) not in shipped]
    if drifted:
        print(
            f"{THEME_RS} no longer matches index.css for {', '.join(drifted)}. "
            f"Run `python3 tools/theme_tokens.py --rust` and paste both tables in.",
            file=sys.stderr,
        )
        return 1
    print(f"{THEME_RS} matches index.css for {', '.join(name for name, _ in tables)}.")
    return 0


def main() -> int:
    flags = sys.argv[1:]
    tables = []
    for name, dark in (("DARK", True), ("LIGHT", False)):
        table = tokens(dark)
        missing = set(table) ^ set(ORDER)
        if missing:
            print(f"token list and ORDER disagree on {sorted(missing)}", file=sys.stderr)
            return 1
        tables.append((name, table))
    if "--check" in flags:
        return check(tables)
    for name, table in tables:
        if "--rust" in flags:
            print(rust_table(name, table))
        else:
            print(f"[{name}]")
            for token in ORDER:
                print(f"  {token:28} {literal(table[token])}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
