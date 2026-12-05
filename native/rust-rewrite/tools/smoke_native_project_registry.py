"""Verify the bundled read-only ACP registry through native project loopback."""

import argparse
from pathlib import Path
import secrets
import tempfile
from urllib.parse import quote

from smoke_native_project_acp_drafts import DRAFTS, launch, sign_in
from smoke_native_project_chat import expect

REGISTRY = f"{DRAFTS}/registry"


def route(query):
    return f"{REGISTRY}?q={quote(query, safe='')}"


def agents(request, path, cookie):
    payload = expect(request("GET", path, headers=cookie), 200)
    assert set(payload) == {"agents"}, "Registry response exposed unrelated fields."
    records = payload["agents"]
    assert isinstance(records, list) and len(records) <= 16
    for record in records:
        assert set(record) == {"id", "name", "version", "description"}, (
            "Registry entry exposed setup, credentials, executable or URL fields."
        )
        assert all(isinstance(x, str) and x and x.isprintable() for x in record.values())
        assert record["id"].isascii() and all(
            char.isalnum() or char in "-_" for char in record["id"]
        )
        assert record["version"] == "Not checked"
        assert all("://" not in value and "\\" not in value for value in record.values())
    assert len({record["id"] for record in records}) == len(records)
    return records


def smoke(server, root):
    state = root / "generated-registry-state"
    state.mkdir(mode=0o700)
    no_match = "generated-private-search-" + secrets.token_hex(16)
    confined = (str(root), no_match)

    with launch(server, state, chat=True, confined=confined) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=False, chat=True)
        expect(request("GET", REGISTRY, headers=cookie), 404)
        expect(request("GET", route("copilot"), headers=cookie), 404)

    with launch(server, state, enabled=True, confined=confined) as (request, nonce, address):
        expect(request("GET", REGISTRY), 401)
        cookie = sign_in(request, nonce, enabled=True)
        for wrong in (
            {"Cookie": None}, {"Cookie": "unknown=invalid"},
            {"Origin": None}, {"Origin": "https://other.invalid"},
            {"Host": "other.invalid"}, {"Origin": f"http://{address}/"},
        ):
            status = 401 if "Cookie" in wrong else 403
            expect(request("GET", REGISTRY, headers={**cookie, **wrong}), status)
        expect(request("POST", REGISTRY, {"q": "copilot"}, cookie), 405)

        initial = expect(request("GET", DRAFTS, headers=cookie), 200)
        assert initial == {"drafts": []}
        default = agents(request, REGISTRY, cookie)
        assert default, "Bundled registry browse unexpectedly empty."
        # Empty browse ties all rows. Keep the stable display-name order,
        # using the ID to break any same-name ties.
        assert default == sorted(default, key=lambda row: (row["name"].lower(), row["id"]))
        description_ties = [row for row in default if "handling" in row["description"].lower()]
        assert len(description_ties) > 1
        assert agents(request, route("HANDLING"), cookie) == description_ties
        assert agents(request, route(""), cookie) == default
        assert agents(request, route("   "), cookie) == default
        assert agents(request, route(no_match), cookie) == []
        assert agents(request, route("😀" * 60), cookie) == []
        assert agents(request, route("x" * 120), cookie) == []

        matches = agents(request, route("COpiLOt"), cookie)
        assert matches and "copilot" in matches[0]["id"].lower()
        assert agents(request, route("   copilot   "), cookie) == matches
        assert agents(request, route(matches[0]["id"]), cookie)[0] == matches[0]
        copilot = agents(request, f"{REGISTRY}?q=GitHub+Cop", cookie)
        assert [row["id"] for row in copilot] == ["github-copilot-cli"]
        open_code = agents(request, route("OpenCode"), cookie)
        assert [row["id"] for row in open_code[:2]] == ["opencode", "opencode-v2"]

        for path in (
            f"{REGISTRY}?q=copilot&q=other",
            f"{REGISTRY}?query=copilot",
            f"{REGISTRY}?q=copilot&limit=1",
            f"{REGISTRY}?q=%",
            f"{REGISTRY}?q=%XY",
            f"{REGISTRY}?q=%FF",
            f"{REGISTRY}?q=%F0%9F%98",
            route("foo\tbar"),
            route("foo\nbar"),
            route("foo\x00bar"),
            route("x" * 121),
            route("😀" * 61),
        ):
            expect(request("GET", path, headers=cookie), 400)

        # A returned bundled registry ID cannot be saved or activated by
        # passing it to the otherwise available local-only draft mutation.
        expect(request("POST", DRAFTS, {
            "selection": {"source": "registry", "agentId": copilot[0]["id"]},
        }, cookie), 400)
        # Browse/search are reads only; they cannot prepare or activate rows.
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == initial
        assert agents(request, REGISTRY, cookie) == default

    with launch(server, state, enabled=True, chat=True, confined=confined) as (request, nonce, _):
        cookie = sign_in(request, nonce, enabled=True, chat=True)
        assert agents(request, route(""), cookie) == default
        assert agents(request, route("copilot"), cookie) == matches
        assert expect(request("GET", DRAFTS, headers=cookie), 200) == initial


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-project-registry-smoke-") as temp:
        smoke(args.server.resolve(), Path(temp).resolve())
    print("Bundled native ACP registry browse, search, and isolation verified over loopback.")
