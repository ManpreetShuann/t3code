"""Verify opt-in original fixture keybindings on authenticated configuration RPCs."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from smoke_fixture_turn import control, login, rpc


@contextmanager
def run_server(binary, state, fixture, enabled):
    nonce = secrets.token_hex(32)
    environment = {**os.environ, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
                   "T3_NATIVE_TEST_KEYBINDINGS": "1" if enabled else "0"}
    args = [binary.resolve(), "--listen", "127.0.0.1:0", "--state-dir", state]
    if fixture:
        args.append("--test-thread-fixture")
    with subprocess.Popen(args, env=environment, stderr=subprocess.PIPE, text=True) as process:
        try:
            line = process.stderr.readline()
            assert line.startswith("Listening on http://"), "Disposable server did not start."
            yield line.split()[2].removeprefix("http://"), environment
        finally:
            process.terminate()
            process.wait(timeout=5)


def test(binary, verify):
    with tempfile.TemporaryDirectory() as temp:
        for fixture, enabled in ((False, True), (True, False), (True, True)):
            state = Path(temp) / f"case-{fixture}-{enabled}"
            state.mkdir()
            # Even a valid config at the printed path cannot alter the synthetic baseline.
            sentinel = state / "keybindings.json"
            sentinel_data = '[{"key":"mod+q","command":"script.fixture-sentinel.run"}]'
            sentinel.write_text(sentinel_data)
            with run_server(binary, state, fixture, enabled) as (address, env), login(address, env, False) as socket:
                full = rpc(socket, "server.getConfig", {}, "get-config")["exit"]["value"]
                assert len(full["keybindings"]) == (93 if fixture and enabled else 0)
                assert full["issues"] == []
                assert "fixture-sentinel" not in json.dumps(full)
                event, = rpc(socket, "subscribeServerConfig", {}, "full-stream")["values"]
                assert event["type"] == "snapshot" and event["config"] == full
                control(socket, "Ack", requestId="full-stream")
                control(socket, "Interrupt", requestId="full-stream", interruptors=[])
                assert json.loads(socket.recv(timeout=4))["requestId"] == "full-stream"
                omitted, = rpc(socket, "subscribeServerConfig",
                    {"omitKeybindings": True}, "omitted-stream")["values"]
                assert omitted["config"] == {**full, "keybindings": []}
                assert rpc(socket, "server.getConfig", {}, "get-again")["exit"]["value"] == full
            assert sentinel.read_text() == sentinel_data
        if verify:
            verifier = Path(__file__).with_name("verify-keybinding-config-schema.mjs")
            subprocess.run(["node", str(verifier)],
                input=json.dumps({"full": full, "event": event, "omitted": omitted}),
                text=True, check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--verify-original-schema", action="store_true")
    args = parser.parse_args()
    test(args.server, args.verify_original_schema)
    print("Authenticated keybinding defaults, fixture gates, stream omission and no-file checks passed.")
