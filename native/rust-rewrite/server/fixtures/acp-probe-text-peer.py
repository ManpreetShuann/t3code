#!/usr/bin/python3
"""A deterministic ACP peer for the Rust process test; no provider calls."""
import json
import os
from pathlib import Path
import sys

VERSION = 1  # FIXTURE_VERSION
SESSION_ID = "fixture-only-session"


def receive(method):
    request = json.loads(sys.stdin.readline())
    assert request["jsonrpc"] == "2.0" and request["method"] == method
    return request["id"], request["params"]


def send(**frame):
    print(json.dumps({"jsonrpc": "2.0", **frame}, ensure_ascii=False), flush=True)


def update(**payload):
    send(method="session/update", params={"sessionId": SESSION_ID, "update": payload})


init_id, init = receive("initialize")
assert init["protocolVersion"] == 2
assert init["clientCapabilities"] == {}
info = {"info": {"name": "fixture", "version": "1"}} if VERSION == 2 else {}
send(id=init_id, result={"protocolVersion": VERSION, **info})
new_id, new = receive("session/new")
assert new_id != init_id
cwd = str(Path.cwd())
assert new == {"cwd": cwd, "mcpServers": []}
assert cwd != str(Path(__file__).resolve().parent)
assert all(os.environ[name] == cwd for name in (
    "HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
    "XDG_STATE_HOME", "APPDATA", "LOCALAPPDATA", "TMPDIR", "TMP", "TEMP", "CODEX_HOME",
))
assert all(name not in os.environ for name in (
    "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GITHUB_TOKEN",
))
send(id=new_id, result={"sessionId": SESSION_ID})

prompt_id, prompt = receive("session/prompt")
assert prompt_id not in (init_id, new_id)
assert prompt == {
    "sessionId": SESSION_ID,
    "prompt": [{"type": "text", "text": "Fixture text, not a live prompt."}],
}
if VERSION == 2:
    send(id=prompt_id, result={})
    message = {"messageId": "message-1"}
else:
    message = {}
for part in ("one ", "two ✓"):
    update(sessionUpdate="agent_message_chunk", content={"type": "text", "text": part}, **message)
if VERSION == 2:
    update(sessionUpdate="state_update", state="idle", stopReason="end_turn")
else:
    send(id=prompt_id, result={"stopReason": "end_turn"})

# No requests, callbacks or installations should come after the fixed turn.
assert not sys.stdin.readline()
Path(__file__).with_name("receipt").write_text(f"{cwd}\n{os.getpid()}")
