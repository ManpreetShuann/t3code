"""Verify original bounded projection against native history from the same test actor."""

import argparse
from contextlib import closing
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
import uuid

from smoke_local_workspace import DEFAULT_READY, listener

PINNED = "02d727552763da9f5440b9c96271f8152dae2454"
SESSION = "/api/auth/browser-session"
NATIVE = "/api/native-projects"
PROTOCOL = "X-T3-Orchestration-Protocol"
FLAGS = "compactTurnItems=1&dedupeBodies=1&compactIds=1&deferWork=1"
RESPONSE_LIMIT = 256 * 1024


def exercise(server, root):
    nonce = secrets.token_hex(32)
    env = {"PATH": os.defpath, "TMPDIR": str(root), "LANG": "C.UTF-8",
           "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
    args = [server, "--listen", "127.0.0.1:0", "--enable-generated-project-composer",
            "--enable-shared-project-history"]
    with listener(args, env, DEFAULT_READY, nonce, root / "synthetic") as address:
        origin = f"http://{address}"
        cookie = None

        def request(method, route, body=None, headers=None):
            request_headers = {"Origin": origin, **(headers or {})}
            if cookie is not None:
                request_headers["Cookie"] = cookie
            if body is not None:
                request_headers["Content-Type"] = "application/json"
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, route, body=json.dumps(body) if body is not None else None,
                             headers=request_headers)
                result = conn.getresponse()
                raw = result.read(RESPONSE_LIMIT + 1)
                assert result.status == 200, f"Unexpected {method} status {result.status}: {route}"
                assert len(raw) <= RESPONSE_LIMIT
                assert nonce.encode() not in raw and str(root).encode() not in raw
                assert result.headers.get("Cache-Control") == "private, no-store"
                return json.loads(raw), result.headers

        session, headers = request("POST", SESSION, {"credential": nonce})
        assert session["authenticated"] is True
        cookie = headers["Set-Cookie"].split(";", 1)[0]
        catalog, _ = request("GET", NATIVE)
        assert len(catalog["projects"]) == 1 and len(catalog["threads"]) == 2
        project = catalog["projects"][0]["id"]
        thread, sibling = (record["id"] for record in catalog["threads"])

        def bounded(thread_id):
            return request("GET", f"/api/orchestration/threads/{thread_id}/bounded?{FLAGS}",
                           headers={PROTOCOL: "2"})[0]

        initial = bounded(thread)
        run_path = f"{NATIVE}/threads/{thread}/runs"
        prompts = ["Shared generated history α", "Second shared prompt café"]
        commands = [str(uuid.uuid4()) for _ in prompts]
        for command, prompt in zip(commands, prompts, strict=True):
            started, _ = request("POST", run_path, {"commandId": command, "text": prompt})
            assert started["phase"] == "running"
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                status, _ = request("GET", f"{run_path}/{command}")
                if status["phase"] == "completed":
                    break
                assert status["phase"] == "running"
                time.sleep(0.04)
            else:
                raise AssertionError("Disposable native run did not complete.")

        native, _ = request("GET", f"{NATIVE}/threads/{thread}/turns")
        assert [row["commandId"] for row in native["turns"]] == commands
        assert [row["text"] for row in native["turns"]] == prompts
        pristine_sibling = bounded(sibling)
        stopped_prompt = "Independent prompt stopped before the generated reply"
        sibling_runs = f"{NATIVE}/threads/{sibling}/runs"
        sibling_start, _ = request("POST", sibling_runs,
                                   {"commandId": commands[0], "text": stopped_prompt})
        assert sibling_start["phase"] == "running"
        stopped, _ = request("POST", f"{sibling_runs}/{commands[0]}/stop")
        assert stopped["phase"] == "stopped"
        sibling_native, _ = request("GET", f"{NATIVE}/threads/{sibling}/turns")
        assert sibling_native["turns"] == []
        return {"threadId": thread, "projectId": project, "initial": initial,
                "snapshot": bounded(thread), "native": native, "sibling": pristine_sibling,
                "stopped": bounded(sibling), "stoppedPrompt": stopped_prompt}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--original-checkout", required=True, type=Path)
    args = parser.parse_args()
    original = args.original_checkout.resolve()
    revision = subprocess.check_output(
        ["git", "-C", str(original), "rev-parse", "HEAD"], text=True, timeout=5
    ).strip()
    assert revision == PINNED, "The golden schema checkout must use the pinned original commit."
    subprocess.run(
        ["git", "-C", str(original), "diff", "--quiet", "HEAD", "--", "packages/contracts/src"],
        check=True, timeout=10,
    )
    with tempfile.TemporaryDirectory(prefix="t3-shared-history-") as directory:
        report = exercise(args.server.resolve(strict=True), Path(directory).resolve())
    script = Path(__file__).with_name("verify-shared-project-history-schema.mjs")
    subprocess.run(["node", "--experimental-strip-types", str(script), str(original)],
                   input=json.dumps(report), text=True, timeout=30, check=True)


if __name__ == "__main__":
    main()
