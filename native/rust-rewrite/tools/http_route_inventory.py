#!/usr/bin/env python3
"""Inventory the plain HTTP routes of the original TypeScript server and of the
Rust port, then print the gap.

The original registers routes three ways:

1. `HttpApiEndpoint.<verb>("name", path, ...)` in
   `packages/contracts/src/environmentHttp.ts`, grouped by `HttpApiGroup.make`
   and implemented by an `HttpApiBuilder.group` layer under `apps/server/src`.
2. `HttpRouter.add("VERB", path, handler)` (or `router.add(...)` inside
   `HttpRouter.use`) anywhere under `apps/server/src`.
3. `McpServer.layerHttp({ path })`, the streamable-HTTP MCP mount.

The Rust port registers axum routes as `.route(path, get(..).post(..))`.

A path argument is a string literal, a module constant, or a template literal
built from constants, so the script collects every `const NAME = "..."`
(TypeScript) and `const NAME: &str = "..."` (Rust) under the scanned roots and
substitutes them.

Usage:

    python3 native/rust-rewrite/tools/http_route_inventory.py [--repo ROOT]
        [--format table|markdown] [--only-gap]
"""

from __future__ import annotations

import argparse
import re
from dataclasses import dataclass, field
from pathlib import Path

# ---------------------------------------------------------------- path constants

TS_CONST = re.compile(
    r"""^\s*(?:export\s+)?const\s+([A-Za-z_][\w]*)\s*(?::[^=\n]+)?=\s*(["'`])([^"'`]*)\2\s*;""",
    re.MULTILINE,
)
RS_CONST = re.compile(
    r"""^\s*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_][\w]*)\s*:\s*&(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;""",
    re.MULTILINE,
)
TEMPLATE_HOLE = re.compile(r"\$\{([A-Za-z_][\w.]*)\}")


def collect_constants(files: list[Path], pattern: re.Pattern[str]) -> dict[str, str]:
    """Name -> literal value, with `${OTHER}` holes resolved where possible."""
    raw: dict[str, str] = {}
    for path in files:
        for match in pattern.finditer(read(path)):
            raw.setdefault(match.group(1), match.group(match.re.groups))
    resolved = dict(raw)
    for _ in range(4):  # constants nest at most a couple of levels deep
        resolved = {name: substitute(value, resolved) for name, value in resolved.items()}
    return resolved


def substitute(value: str, constants: dict[str, str]) -> str:
    def hole(match: re.Match[str]) -> str:
        return constants.get(match.group(1).rsplit(".", 1)[-1], match.group(0))

    return TEMPLATE_HOLE.sub(hole, value)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def resolve(argument: str, constants: dict[str, str]) -> str | None:
    """A call argument as a path, or None when it is not one."""
    argument = argument.strip()
    if len(argument) >= 2 and argument[0] in "\"'`" and argument[-1] == argument[0]:
        return substitute(argument[1:-1], constants)
    name = argument.rsplit("::", 1)[-1].rsplit(".", 1)[-1]
    return constants.get(name)


def arguments(text: str, after: int) -> list[str]:
    """Top-level arguments of the call whose `(` sits at `after`."""
    depth = 0
    quote: str | None = None
    out: list[str] = []
    start = after + 1
    index = after
    while index < len(text):
        char = text[index]
        if quote is not None:
            if char == "\\":
                index += 2
                continue
            if char == quote:
                quote = None
            index += 1
            continue
        if char in "\"'`":
            quote = char
        elif char in "([{":
            depth += 1
            if depth == 1:
                start = index + 1
        elif char in ")]}":
            depth -= 1
            if depth == 0:
                out.append(text[start:index])
                return out
        elif char == "," and depth == 1:
            out.append(text[start:index])
            start = index + 1
        index += 1
    return out


def normalize(path: str) -> str:
    """One spelling for the same route across the two frameworks.

    axum writes parameters as `{name}` and the catch-all as `{*rest}`; the
    original writes `:name` and `*`. Parameter names differ freely, so they
    collapse to `:p`.
    """
    path = re.sub(r"\{\*[^}]*\}", "*", path)
    path = re.sub(r"\{[^}]*\}", ":p", path)
    path = re.sub(r":[A-Za-z_]\w*", ":p", path)
    return path.rstrip("/") if len(path) > 1 else path


# ---------------------------------------------------------------- route records


@dataclass(frozen=True)
class Route:
    method: str
    path: str
    source: str

    @property
    def key(self) -> tuple[str, str]:
        return (self.method.upper(), normalize(self.path))


@dataclass
class Inventory:
    original: list[Route] = field(default_factory=list)
    rust: list[Route] = field(default_factory=list)


# ---------------------------------------------------------------- original side

API_GROUP = re.compile(r"""HttpApiGroup\.make\(\s*["'](\w+)["']\s*\)""")
API_ENDPOINT = re.compile(
    r"""HttpApiEndpoint\.(get|post|put|patch|del|delete|head)\("""
)
ROUTER_ADD = re.compile(r"""(?:HttpRouter|router)\.add\(""")
MCP_MOUNT = re.compile(r"""McpServer\.layerHttp\(""")
MCP_PATH = re.compile(r"""path:\s*([^,\n]+)""")
VERB = {"del": "DELETE", "delete": "DELETE", "*": "ANY"}


def verb(raw: str) -> str:
    return VERB.get(raw.lower(), raw.upper())


def api_routes(contracts: Path, constants: dict[str, str]) -> list[Route]:
    """Endpoints declared on `EnvironmentHttpApi`, in declaration order."""
    text = read(contracts)
    groups = [(match.start(), match.group(1)) for match in API_GROUP.finditer(text)]
    routes: list[Route] = []
    for match in API_ENDPOINT.finditer(text):
        args = arguments(text, match.end() - 1)
        if not args:
            continue
        name = (resolve(args[0], {}) or "").strip()
        # `HttpApiEndpoint.get("authorize")` with no path serves `/<name>`.
        path = resolve(args[1], constants) if len(args) > 1 else f"/{name}"
        if path is None:
            path = f"<unresolved {args[1].strip()}>"
        group = next((g for start, g in reversed(groups) if start < match.start()), "?")
        routes.append(
            Route(verb(match.group(1)), path, f"{contracts.name} ({group}.{name})")
        )
    return routes


def router_routes(server_src: Path, repo: Path, constants: dict[str, str]) -> list[Route]:
    routes: list[Route] = []
    for path in sorted(server_src.rglob("*.ts")):
        if path.name.endswith((".test.ts", ".testkit.ts")):
            continue
        text = read(path)
        source = str(path.relative_to(repo))
        for match in ROUTER_ADD.finditer(text):
            args = arguments(text, match.end() - 1)
            if len(args) < 2:
                continue
            method = resolve(args[0], {})
            route = resolve(args[1], constants)
            if method is None or route is None or not route.startswith("/"):
                if method is not None and route == "*":
                    routes.append(Route(verb(method), "*", source))
                continue
            routes.append(Route(verb(method), route, source))
        for mount in MCP_MOUNT.finditer(text):
            args = arguments(text, mount.end() - 1)
            found = MCP_PATH.search(args[0] if args else "")
            if found is None:
                continue
            mounted = resolve(found.group(1).strip(), constants)
            if mounted is None:
                continue
            routes.append(Route("POST", mounted, source))
            routes.append(Route("GET", mounted, source))
    return routes


# ------------------------------------------------------------------- rust side

RS_ROUTE = re.compile(r"""\.route\(""")
RS_METHOD = re.compile(r"\b(get|post|put|patch|delete|head|options|any)\s*\(")


def rust_routes(server_src: Path, repo: Path, constants: dict[str, str]) -> list[Route]:
    routes: list[Route] = []
    for path in sorted(server_src.rglob("*.rs")):
        text = read(path)
        source = str(path.relative_to(repo.parent))
        # Prefer unqualified constants from the Rust module declaring the route.
        # Modules routinely use the same local name (for example PATH).
        local = constants | collect_constants([path], RS_CONST)
        for match in RS_ROUTE.finditer(text):
            args = arguments(text, match.end() - 1)
            if len(args) < 2:
                continue
            route = resolve(args[0], local)
            if route is None or not route.startswith("/"):
                continue
            for method in RS_METHOD.findall(args[1]):
                routes.append(Route(verb(method), route, source))
    return routes


# ----------------------------------------------------------------------- report


def build(repo: Path) -> Inventory:
    contracts_src = repo / "packages/contracts/src"
    server_src = repo / "apps/server/src"
    shared_src = repo / "packages/shared/src"
    rust = repo / "native/rust-rewrite"

    ts_files = [
        path
        for root in (contracts_src, server_src, shared_src)
        for path in sorted(root.rglob("*.ts"))
        if not path.name.endswith((".test.ts", ".testkit.ts"))
    ]
    ts_constants = collect_constants(ts_files, TS_CONST)
    rs_constants = collect_constants(
        [
            path
            for root in (rust / "server/src", rust / "protocol/src")
            for path in sorted(root.rglob("*.rs"))
        ],
        RS_CONST,
    )

    original = api_routes(contracts_src / "environmentHttp.ts", ts_constants)
    original += router_routes(server_src, repo, ts_constants)
    return Inventory(original, rust_routes(rust / "server/src", rust, rs_constants))


def rows(inventory: Inventory) -> list[tuple[str, str, str, str]]:
    served: dict[tuple[str, str], Route] = {}
    for route in inventory.rust:
        served.setdefault(route.key, route)
    wildcards = {
        key: route for key, route in served.items() if key[1].endswith("*") or key[0] == "ANY"
    }

    def status(route: Route) -> str:
        if route.key in served:
            return f"served ({served[route.key].source})"
        for (method, path), rust in wildcards.items():
            prefix = path.rstrip("*").rstrip("/")
            if method in (route.method.upper(), "ANY") and normalize(route.path).startswith(prefix):
                return f"covered by {path} ({rust.source})"
        return "MISSING"

    table: list[tuple[str, str, str, str]] = []
    seen: set[tuple[str, str, str]] = set()
    for route in inventory.original:
        mark = (*route.key, route.source)
        if mark in seen:
            continue
        seen.add(mark)
        table.append((route.method.upper(), route.path, route.source, status(route)))
    return table


def render(table: list[tuple[str, str, str, str]], markdown: bool) -> str:
    head = ("METHOD", "PATH", "ORIGINAL FILE", "RUST STATUS")
    if markdown:
        lines = ["| " + " | ".join(head) + " |", "| --- | --- | --- | --- |"]
        lines += ["| " + " | ".join(row) + " |" for row in table]
        return "\n".join(lines)
    widths = [max(len(row[index]) for row in [head, *table]) for index in range(4)]
    body = [head, tuple("-" * width for width in widths), *table]
    return "\n".join(
        "  ".join(value.ljust(widths[index]) for index, value in enumerate(row)).rstrip()
        for row in body
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=None)
    parser.add_argument("--format", choices=("table", "markdown"), default="table")
    parser.add_argument("--only-gap", action="store_true")
    args = parser.parse_args()

    repo = args.repo
    if repo is None:
        repo = next(
            parent
            for parent in Path(__file__).resolve().parents
            if (parent / "apps/server/src").is_dir() and (parent / "native/rust-rewrite").is_dir()
        )

    inventory = build(repo)
    table = rows(inventory)
    missing = [row for row in table if row[3] == "MISSING"]
    print(render(missing if args.only_gap else table, args.format == "markdown"))
    print()
    print(
        f"original routes: {len(table)}   "
        f"rust routes registered: {len({route.key for route in inventory.rust})}   "
        f"gap: {len(missing)}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
