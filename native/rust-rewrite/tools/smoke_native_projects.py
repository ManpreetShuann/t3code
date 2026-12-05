"""Exercise the opt-in Rust project catalog over authenticated disposable loopback."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
from uuid import uuid4

from smoke_local_workspace import DEFAULT_READY, clean_env, listener

CATALOG = "/api/native-projects"
DISPATCH = f"{CATALOG}/dispatch"
LOGIN = "/api/auth/browser-session"
RESPONSE_LIMIT = 256 * 1024


@contextmanager
def server(binary, root, state, enabled):
    nonce = secrets.token_hex(32)
    env = {
        **clean_env(),
        "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce,
        "TMPDIR": str(root),
    }
    for flag in ("T3_NATIVE_TEST_PROVIDER_CATALOG", "T3_NATIVE_TEST_KEYBINDINGS"):
        env.pop(flag, None)
    mode = "--native-project-metadata" if enabled else "--test-thread-fixture"
    argv = [str(binary), "--listen", "127.0.0.1:0", "--state-dir", str(state), mode]
    with listener(argv, env, DEFAULT_READY, nonce, state) as address:
        origin = f"http://{address}"

        def request(method, path=CATALOG, body=None, headers=None):
            actual = {"Origin": origin}
            if body is not None:
                actual["Content-Type"] = "application/json"
            if headers:
                for name, value in headers.items():
                    if value is None:
                        actual.pop(name, None)
                    else:
                        actual[name] = value
            payload = body if isinstance(body, bytes) else (
                json.dumps(body) if body is not None else None
            )
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, path, payload, actual)
                response = conn.getresponse()
                raw = response.read(RESPONSE_LIMIT + 1)
                assert len(raw) <= RESPONSE_LIMIT, "Metadata response exceeded smoke cap."
                assert nonce.encode() not in raw and str(state).encode() not in raw
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                parsed = json.loads(raw) if raw else None
                return response.status, parsed, response.headers

        yield request, nonce, address


def expect(result, status):
    actual, body, _ = result
    assert actual == status, f"Expected HTTP {status}, got {actual}."
    return body


def sign_in(request, nonce, enabled):
    result = request("POST", LOGIN, {"credential": nonce})
    body = expect(result, 200)
    assert body.get("authenticated") is True
    assert ("native-projects:write" in body["scopes"]) == enabled
    cookie = result[2].get("Set-Cookie")
    assert cookie and "HttpOnly" in cookie and "SameSite=Strict" in cookie
    return {"Cookie": cookie.split(";", 1)[0]}


def command(kind, **fields):
    return {"type": kind, "commandId": str(uuid4()), **fields}


def check_desktop(desktop, address, nonce):
    result = subprocess.run(
        [str(desktop), "--server", address, "--check-native-projects"],
        env={**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce},
        capture_output=True, text=True, timeout=12, check=False,
    )
    assert result.returncode == 0, "The headless native catalog client failed."
    # A single generic acknowledgement prevents IDs, names, tokens, and
    # persisted metadata from accidentally becoming CLI output.
    assert result.stdout.splitlines() == ["Loaded native project and thread metadata."]
    assert not result.stderr


def smoke(binary, desktop=None):
    with tempfile.TemporaryDirectory(prefix="t3-native-project-smoke-") as scratch:
        root = Path(scratch).resolve()
        state = root / "owned-catalog"
        state.mkdir(mode=0o700)
        inactive = root / "disposable-fixture"
        inactive.mkdir(mode=0o700)
        proj_a, proj_b, missing, first, second = [str(uuid4()) for _ in range(5)]
        title = "Generated project"
        create_a = command("project.create", projectId=proj_a, title=title)
        create_b = command("project.create", projectId=proj_b, title=title)
        create_thread_a = command("thread.create", projectId=proj_a, threadId=first,
                                  title="Generated thread")
        create_thread_b = command("thread.create", projectId=proj_b, threadId=second,
                                  title="Generated thread")
        wrong_parent = {**create_thread_a, "projectId": missing}
        rename_proj = command("project.update", projectId=proj_a, title="Renamed café")
        rename_thread = command("thread.metadata.update", threadId=second, title="Renamed thread")
        archive_first = command("thread.archive", threadId=first)
        restore_first = command("thread.unarchive", threadId=first)
        archive_second = command("thread.archive", threadId=second)

        with server(binary, root, inactive, False) as (request, nonce, _):
            cookie = sign_in(request, nonce, False)
            expect(request("GET", headers=cookie), 404)
            expect(request("POST", DISPATCH, create_a, cookie), 404)

        with server(binary, root, state, True) as (request, nonce, _):
            expect(request("GET"), 401)
            expect(request("POST", DISPATCH, create_a), 401)
            cookie = sign_in(request, nonce, True)
            expect(request("POST", LOGIN, {"credential": nonce}), 401)

            for bad_header in (
                {"Origin": None},
                {"Origin": "http://other.invalid"},
                {"Host": "other.invalid"},
            ):
                expect(request("GET", headers={**cookie, **bad_header}), 403)
                expect(request("POST", DISPATCH, create_a, {**cookie, **bad_header}), 403)

            assert expect(request("GET", headers=cookie), 200) == {
                "sequence": 0, "projects": [], "threads": [],
            }

            def invoke(value, status=200):
                return expect(request("POST", DISPATCH, value, cookie), status)

            replay_receipt = invoke(create_a)
            assert replay_receipt == {"sequence": 1}
            assert invoke(create_a) == replay_receipt
            invoke({**create_a, "title": "Changed same command"}, 409)
            invoke({**create_a, "commandId": str(uuid4())}, 409)
            invoke({**create_b, "projectId": "not-a-uuid"}, 400)
            invoke({**create_b, "title": " \n "}, 400)
            invoke({**create_b, "workspaceRoot": str(root)}, 400)
            invoke(b"{broken", 400)
            invoke(wrong_parent, 404)
            assert invoke(create_b) == {"sequence": 2}
            assert invoke(create_thread_a) == {"sequence": 3}
            assert invoke(create_thread_b) == {"sequence": 4}

            catalog = expect(request("GET", headers=cookie), 200)
            assert catalog["sequence"] == 4
            assert {p["id"]: p["title"] for p in catalog["projects"]} == {
                proj_a: title, proj_b: title,
            }
            assert {t["id"]: t["projectId"] for t in catalog["threads"]} == {
                first: proj_a, second: proj_b,
            }

            assert invoke(rename_proj) == {"sequence": 5}
            assert invoke(rename_thread) == {"sequence": 6}
            assert invoke(create_a) == replay_receipt

            for kind in ("thread.archive", "thread.unarchive"):
                invoke(command(kind, threadId=missing), 404)
            invoke({**archive_first, "title": "Not an archive parameter"}, 400)
            invoke(restore_first, 409)
            assert invoke(archive_first) == {"sequence": 7}
            assert invoke(archive_first) == {"sequence": 7}
            invoke(command("thread.archive", threadId=first), 409)
            assert expect(request("GET", headers=cookie), 200)["sequence"] == 7

            assert invoke(restore_first) == {"sequence": 8}
            # Replayed commands produce their original receipt without
            # undoing later successful transitions.
            assert invoke(archive_first) == {"sequence": 7}
            assert invoke(command("thread.archive", threadId=first)) == {"sequence": 9}
            assert invoke(restore_first) == {"sequence": 8}
            during_archive = expect(request("GET", headers=cookie), 200)
            assert during_archive["sequence"] == 9
            assert {row["id"]: row["archivedSequence"] for row in during_archive["threads"]} == {
                first: 9, second: None,
            }
            assert invoke(command("thread.unarchive", threadId=first)) == {"sequence": 10}
            assert invoke(archive_second) == {"sequence": 11}
            saved = expect(request("GET", headers=cookie), 200)
            assert saved["sequence"] == 11
            assert sorted(saved["projects"], key=lambda item: item["id"]) == sorted([
                {"id": proj_a, "title": "Renamed café"},
                {"id": proj_b, "title": title},
            ], key=lambda item: item["id"])
            assert sorted(saved["threads"], key=lambda item: item["id"]) == sorted([
                {
                    "id": first, "projectId": proj_a, "title": "Generated thread",
                    "archivedSequence": None,
                },
                {
                    "id": second, "projectId": proj_b, "title": "Renamed thread",
                    "archivedSequence": 11,
                },
            ], key=lambda item: item["id"])

        with server(binary, root, state, True) as (request, nonce, _):
            expect(request("GET", headers=cookie), 401)
            cookie = sign_in(request, nonce, True)
            assert expect(request("GET", headers=cookie), 200) == saved
            assert expect(request("POST", DISPATCH, create_a, cookie), 200) == replay_receipt
            for prior, sequence in (
                (archive_first, 7), (restore_first, 8), (archive_second, 11),
            ):
                assert expect(request("POST", DISPATCH, prior, cookie), 200) == {
                    "sequence": sequence,
                }
            assert expect(request("GET", headers=cookie), 200) == saved

        if desktop is not None:
            # Bootstrap leases are single-use. The desktop gets a fresh
            # listener/session while reading the same persisted catalog.
            with server(binary, root, state, True) as (_, nonce, address):
                check_desktop(desktop, address, nonce)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    smoke(args.server.resolve(), args.desktop.resolve() if args.desktop else None)
    print("Native project and thread metadata verified over loopback and after restart.")
    if args.desktop:
        print("The headless native catalog client loaded the persisted metadata.")
