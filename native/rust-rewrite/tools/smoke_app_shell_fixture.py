"""Check the native shell's two real loopback read probes, without a window."""
import argparse
import json
from pathlib import Path
import tempfile

from websockets.exceptions import ConnectionClosed

from smoke_fixture_turn import authenticate, rpc
from smoke_native_thread import server_for


def smoke(binary):
    expected = json.loads(
        (Path(__file__).resolve().parent.parent / "server/fixtures/read-only-server-settings.json")
        .read_text()
    )
    with tempfile.TemporaryDirectory(prefix="t3-shell-check-") as state:
        with server_for(binary, state, fixture=True) as (address, environment):
            open_socket = authenticate(address, environment, False)
            with open_socket() as socket:
                assert rpc(socket, "orchestration.getThreadTitles", {"threadIds": []}, "home")[
                    "exit"
                ] == {"_tag": "Success", "value": {}}
                assert rpc(socket, "server.getSettings", {}, "general")[
                    "exit"
                ] == {"_tag": "Success", "value": expected}
            for tag, payload in [
                ("orchestration.getThreadTitles", {"threadIds": ["launch-check-thread"]}),
                ("server.updateSettings", {"patch": {}}),
            ]:
                with open_socket() as socket:
                    try:
                        rpc(socket, tag, payload, "blocked")
                    except ConnectionClosed as error:
                        assert error.rcvd is not None and error.rcvd.code == 1008
                    else:
                        raise AssertionError(f"Preview unexpectedly accepted {tag}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    smoke(parser.parse_args().server)
    print("App shell settings and empty title probes passed; title lookups and writes were refused.")
