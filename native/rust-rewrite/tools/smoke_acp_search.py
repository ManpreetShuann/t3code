"""Verify authenticated, opt-in offline ACP Registry search against the original shape."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc
from smoke_provider_catalog import run_server


def smoke(binary, verify_schema):
    cases = []
    with tempfile.TemporaryDirectory() as state:
        for index, (fixture, catalog) in enumerate([(False, True), (True, False), (True, True)]):
            current = str(Path(state) / str(index))
            with run_server(binary, current, fixture, catalog) as (address, env), login(address, env, False) as socket:
                if not (fixture and catalog):
                    response = rpc(socket, "server.searchAcpRegistry", {"query": ""}, "disabled")
                    assert response["exit"]["_tag"] == "Failure"
                    disabled = response["exit"]["cause"][0]["error"]
                    assert disabled["_tag"] == "AcpRegistryOperationError"
                    assert disabled["reason"] == "registry_unavailable"
                    assert rpc(socket, "server.probe", {}, "still-connected")["exit"]["_tag"] == "Success"
                    continue
                for i, (payload, expected) in enumerate([
                    ({"query": ""}, ["rust-fixture-atlas", "rust-fixture-beacon"]),
                    ({"query": "  BEA "}, ["rust-fixture-beacon"]),
                    ({"query": "documentation"}, ["rust-fixture-atlas"]),
                    ({"query": "fixture", "limit": 1.0}, ["rust-fixture-atlas"]),
                    ({"query": "not-found-at-all"}, []),
                ]):
                    response = rpc(socket, "server.searchAcpRegistry", payload, f"search-{i}")
                    assert response["exit"]["_tag"] == "Success"
                    value = response["exit"]["value"]
                    assert [row["id"] for row in value["agents"]] == expected
                    for row in value["agents"]:
                        assert row["distribution"] == ("npx" if row["id"].endswith("atlas") else "uvx")
                        assert row["integrity"] == "registry"
                        assert all(row[key] is None for key in ["license", "website", "repository", "icon"])
                        assert set(row) == {"id", "name", "version", "description", "authors", "license",
                                            "website", "repository", "icon", "distribution", "integrity"}
                    cases.append({"payload": payload, "value": value})
        if verify_schema:
            subprocess.run(
                ["node", str(Path(__file__).with_name("verify-acp-search-schema.mjs"))],
                input=json.dumps({"cases": cases, "disabled": disabled}),
                text=True, check=True, timeout=15,
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    options = parser.parse_args()
    smoke(options.server, options.verify_original_schema)
    print("Authenticated ACP call, both opt-in gates, ranking, limit, and empty results passed.")
