#!/usr/bin/env python3
"""List the original settings rows per page, from the web app's own registry.

`apps/web/src/components/settings/settingsSearch.ts` holds
`SETTINGS_SEARCH_ITEMS`: one entry per searchable setting, carrying the row's
anchor id, its English title, the page it lives on, its scope and the terms it
answers to. Each settings panel renders a row's title and id from this registry
(`useSearchableSetting()(id)`), so this is the authoritative per-page row list
for a GPUI port, and the anchor id is what `/settings/<page>#<id>` reveals.

Usage:
  settings_rows_b.py --page /settings/general
  settings_rows_b.py --all                  # every page, grouped
  settings_rows_b.py --all --terms          # include the search terms
  settings_rows_b.py --counts               # rows per page
Options:
  --source <path>   defaults to apps/web/src/components/settings/settingsSearch.ts
                    resolved from the repository root this file sits in.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

DEFAULT_SOURCE = "apps/web/src/components/settings/settingsSearch.ts"

ARRAY_START = re.compile(r"^export const SETTINGS_SEARCH_ITEMS = \[")
# Fields are read from one entry's whole text, so a msg() wrapped over several
# lines by the formatter still yields its first string literal.
PLAIN_FIELD = re.compile(r"\b(id|targetId|to|scope):\s*\"([^\"]*)\"")
TITLE_QUOTED = re.compile(r"\btitle:\s*msg\((?:\{[^}]*\},?\s*)?\s*\"((?:[^\"\\]|\\.)*)\"")
TITLE_TEMPLATE = re.compile(r"\btitle:\s*msg(?:\(\{[^}]*\}\))?`([^`]*)`")
TERMS = re.compile(r"\bsearchTerms:\s*\[\s*msg\(\s*\"((?:[^\"\\]|\\.)*)\"", re.S)
FLAG = re.compile(r"\b(\w+):\s*true\b")


def repo_root() -> str:
    here = os.path.abspath(os.path.dirname(__file__))
    # tools/ -> rust-rewrite/ -> native/ -> repo root
    return os.path.abspath(os.path.join(here, "..", "..", ".."))


def read_entries(path: str) -> list[dict[str, object]]:
    with open(path, encoding="utf-8") as handle:
        lines = handle.readlines()
    start = next((index for index, line in enumerate(lines) if ARRAY_START.match(line)), None)
    if start is None:
        raise SystemExit(f"{path}: SETTINGS_SEARCH_ITEMS not found")

    # Cut the array into entries by brace depth, then read each entry's fields
    # from its whole text.
    chunks: list[str] = []
    current: list[str] = []
    depth = 0
    for line in lines[start + 1 :]:
        if depth == 0 and (line.startswith("] as const") or line.startswith("];")):
            break
        if depth == 0 and line.strip().startswith("{"):
            current = []
            depth = 1
            continue
        if depth == 0:
            continue
        depth += line.count("{") + line.count("[") - line.count("}") - line.count("]")
        if depth <= 0:
            chunks.append("".join(current))
            depth = 0
            continue
        current.append(line)

    entries: list[dict[str, object]] = []
    for chunk in chunks:
        entry: dict[str, object] = {"flags": []}
        for name, value in PLAIN_FIELD.findall(chunk):
            entry.setdefault(name, value)
        title = TITLE_QUOTED.search(chunk) or TITLE_TEMPLATE.search(chunk)
        if title:
            entry["title"] = title.group(1)
        terms = TERMS.search(chunk)
        if terms:
            entry["searchTerms"] = terms.group(1)
        flags = entry["flags"]
        assert isinstance(flags, list)
        for flag in FLAG.findall(chunk):
            if flag not in ("id", "targetId", "to", "scope", "title"):
                flags.append(flag)
        if "id" in entry:
            entries.append(entry)
    return entries


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source")
    parser.add_argument("--page", help="e.g. /settings/general")
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--counts", action="store_true")
    parser.add_argument("--terms", action="store_true")
    args = parser.parse_args()

    source = args.source or os.path.join(repo_root(), DEFAULT_SOURCE)
    entries = read_entries(source)

    pages: dict[str, list[dict[str, object]]] = {}
    for entry in entries:
        page = str(entry.get("to", "?"))
        pages.setdefault(page, []).append(entry)

    if args.counts:
        for page in sorted(pages):
            print(f"{len(pages[page]):4}  {page}")
        print(f"{len(entries):4}  TOTAL")
        return 0

    selected = (
        {args.page: pages.get(args.page, [])}
        if args.page
        else pages
        if args.all
        else None
    )
    if selected is None:
        parser.print_help()
        return 2

    for page in sorted(selected):
        rows = selected[page]
        print(f"\n## {page}  ({len(rows)} rows)")
        for row in rows:
            anchor = row.get("targetId") or row.get("id")
            scope = row.get("scope", "")
            flags = row.get("flags") or []
            assert isinstance(flags, list)
            extra = " ".join(str(flag) for flag in flags)
            print(f"- `{row.get('id')}` -> \"{row.get('title')}\"")
            detail = [part for part in (f"anchor #{anchor}", scope, extra) if part]
            if detail:
                print(f"    {' | '.join(str(part) for part in detail)}")
            if args.terms and row.get("searchTerms"):
                print(f"    terms: {row['searchTerms']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
