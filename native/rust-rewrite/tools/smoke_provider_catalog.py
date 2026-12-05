"""Verify opted-in public fixture provider metadata and absence of live secrets."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from smoke_fixture_turn import login, rpc


SENTINEL = "sentinel-test-provider-secret-should-not-be-returned"


@contextmanager
def run_server(binary, state_dir, fixture, catalog):
    args = [str(binary.resolve()), "--listen", "127.0.0.1:0", "--state-dir", state_dir]
    if fixture:
        args.append("--test-thread-fixture")
    env = {**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": secrets.token_hex(32),
           "T3_NATIVE_TEST_PROVIDER_CATALOG": "1" if catalog else "0",
           "OPENAI_API_KEY": SENTINEL, "CODEX_HOME": "/nonexistent/" + SENTINEL}
    proc = subprocess.Popen(args, env=env, stderr=subprocess.PIPE, text=True)
    try:
        address = proc.stderr.readline().split()[2].removeprefix("http://")
        yield address, env
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def smoke(binary, verify_schema):
    with tempfile.TemporaryDirectory() as state:
        for index, (fixture, catalog) in enumerate([(False, True), (True, False), (True, True)]):
            current = str(Path(state) / str(index))
            with run_server(binary, current, fixture, catalog) as (address, env), login(address, env, False) as socket:
                config = rpc(socket, "server.getConfig", {}, "get")["exit"]["value"]
                providers = config["providers"]
                if not (fixture and catalog):
                    assert providers == []
                    continue
                assert [(entry["instanceId"], entry["driver"]) for entry in providers] == [
                    ("rust-fixture-codex", "codex"), ("rust-fixture-acp", "acpRegistry"),
                ]
                for entry in providers:
                    assert entry["status"] == "disabled" and entry["availability"] == "unavailable"
                    assert not entry["installed"] and not entry["enabled"] and entry["version"] is None
                    assert entry["auth"] == {"status": "unknown"}
                    assert entry["models"] == entry["slashCommands"] == entry["skills"] == []
                    assert not {"runtimePaths", "workspaceSnapshots", "setup", "nativeSessions"}.intersection(entry)
                event, = rpc(socket, "subscribeServerConfig", {}, "watch")["values"]
                assert event["type"] == "snapshot" and event["config"] == config
                assert SENTINEL not in json.dumps(event)

        if verify_schema:
            subprocess.run(
                ["node", str(Path(__file__).with_name("verify-provider-catalog-schema.mjs"))],
                input=json.dumps({"config": config, "event": event}), text=True, check=True, timeout=15,
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    options = parser.parse_args()
    smoke(options.server, options.verify_original_schema)
    print("Authenticated provider fixture gates, config parity, and no-secret checks passed.")
