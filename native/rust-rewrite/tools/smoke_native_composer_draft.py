"""Check explicit unsent synthetic ACP drafts without sending their generated text."""

import argparse
from contextlib import closing
import http.client
import json
from pathlib import Path
import secrets
import tempfile
from uuid import UUID, uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import clean_env
from smoke_native_project_chat import CATALOG, DISPATCH, command, expect, launch, login, path, send
from smoke_native_project_runs import routes, snapshot, wait

EMPTY = {"draft": None}
DESKTOP_OK = "Loaded a saved unsent Preview draft."


def read(request, route, cookie, expected):
    assert expect(request("GET", route, headers=cookie), 200) == expected


def stored(request, route, cookie, text, expected_revision):
    result = expect(request(
        "PUT", route, {"text": text, "expectedRevision": expected_revision}, cookie,
    ), 200)
    assert set(result) == {"draft"} and set(result["draft"]) == {"text", "revision"}
    draft = result["draft"]
    assert draft["text"] == text
    revision = UUID(draft["revision"])
    assert revision.version == 4 and str(revision) == draft["revision"]
    return result


def no_disclosure(result, status, generated):
    reply = expect(result, status)
    encoded = json.dumps(reply, ensure_ascii=False)
    assert generated not in encoded


def raw_rejected(address, method, route, cookie, body, generated):
    with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
        conn.request(method, route, body, {
            **cookie, "Origin": f"http://{address}", "Content-Type": "application/json",
        })
        reply = conn.getresponse()
        raw = reply.read(8193)
        assert reply.status == 400 and len(raw) <= 8192
        assert generated.encode() not in raw
        assert reply.getheader("Cache-Control") == "private, no-store"


def draft_path(thread):
    return f"{CATALOG}/threads/{thread}/composer-draft"


def probe_desktop(server, desktop, state, thread, private, *, enabled, expected):
    with launch(server, state, enabled) as (_, nonce, address):
        rc, out, err = run([
            desktop, "--server", address, "--check-native-projects",
            "--check-native-project-composer-draft", thread,
        ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)})
        assert not SECRET_SHAPE.search(out + err)
        assert not any(v in out + err for v in (thread, nonce, str(state), *private))
        if expected:
            assert rc == 0 and out.splitlines() == [DESKTOP_OK] and not err
        else:
            assert rc != 0 and not out and err


def smoke(server, state, desktop=None):
    project, first, second, missing = (str(uuid4()) for _ in range(4))
    left, right = draft_path(first), draft_path(second)
    clear_left, clear_right = f"{left}/clear", f"{right}/clear"
    marker = "generated-secret-like-draft-" + secrets.token_hex(12)
    first_text = f"  {marker}\t\nGenerated unsent café 😀\n"
    second_text = f"Changed locally: {marker}\nwithout sending. "
    unset = {"expectedRevision": None}
    initial_write = {"text": first_text, **unset}
    operations = [("GET", left, None), ("PUT", left, initial_write), ("POST", clear_left, unset)]

    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated unsent draft project",
        ), cookie), 200)
        for thread in (first, second):
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title="Generated unsent thread",
            ), cookie), 200)
        for method, route, body in operations:
            no_disclosure(request(method, route, body, cookie), 404, marker)

    with launch(server, state, True) as (request, nonce, address):
        for method, route, body in operations:
            no_disclosure(request(method, route, body), 401, marker)
        cookie = login(request, nonce, True)
        for method, route, body in operations:
            for invalid in (
                {"Origin": None}, {"Origin": f"http://{address}/"},
                {"Origin": "http://other.invalid"}, {"Host": "other.invalid"},
            ):
                no_disclosure(request(method, route, body, {**cookie, **invalid}), 403, marker)
            no_disclosure(request(method, f"{route}?draft=generated", body, cookie), 400, marker)
        for target, status in ((draft_path(missing), 404), (draft_path("not-a-uuid"), 400)):
            no_disclosure(request("GET", target, headers=cookie), status, marker)
            no_disclosure(request("PUT", target, initial_write, cookie), status, marker)
            no_disclosure(request("POST", f"{target}/clear", unset, cookie), status, marker)
        assert expect(request("HEAD", left, headers=cookie), 405) is None

        read(request, left, cookie, EMPTY)
        read(request, right, cookie, EMPTY)
        assert expect(request("POST", clear_left, unset, cookie), 204) is None
        expect(request("POST", path(first), send("Generated history preceding unsent draft"), cookie),
               200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        prior = expect(request("GET", path(first), headers=cookie), 200)
        prior_other = expect(request("GET", path(second), headers=cookie), 200)
        assert catalog["sequence"] == 3 and len(prior["turns"]) == 1

        for malformed in (
            {}, {"text": first_text}, {"text": "", **unset}, {"text": None, **unset},
            {"text": "😀" * 129, **unset}, {**initial_write, "send": True},
            {**initial_write, "expectedRevision": "bad-revision"},
            {**initial_write, "expectedRevision": "ABCDEFAB-ABCD-4ABC-8ABC-ABCDEFABCDEF"},
        ):
            no_disclosure(request("PUT", left, malformed, cookie), 400, marker)
        no_disclosure(request("PUT", left, {"text": "x" * 4100, **unset}, cookie), 413, marker)
        for malformed in ({}, {"expectedRevision": False}, {**unset, "text": "unsupported"}):
            no_disclosure(request("POST", clear_left, malformed, cookie), 400, marker)
        no_disclosure(request("POST", clear_left, {"expectedRevision": "x" * 129}, cookie),
                      413, marker)
        for body in (
            b'{"text":"generated placeholder","expectedRevision":',
            b'{"text":"generated placeholder","text":"second","expectedRevision":null}',
            b'{"text":"generated placeholder","expectedRevision":null,"expectedRevision":null}',
        ):
            raw_rejected(address, "PUT", left, cookie, body, marker)
        raw_rejected(address, "POST", clear_left, cookie,
                     b'{"expectedRevision":null,"expectedRevision":null}', marker)
        read(request, left, cookie, EMPTY)

        one = stored(request, left, cookie, first_text, None)
        rev1 = one["draft"]["revision"]
        read(request, left, cookie, one)
        read(request, right, cookie, EMPTY)
        # Auth failures must also stay redacted after the sensitive-looking
        # generated fixture exists in the authorized thread.
        no_disclosure(request("GET", left), 401, marker)
        no_disclosure(request("GET", left, headers={**cookie, "Origin": "http://other.invalid"}),
                      403, marker)
        for expected in (None, str(uuid4())):
            no_disclosure(request("PUT", left, {"text": second_text, "expectedRevision": expected},
                                  cookie), 409, marker)
            no_disclosure(request("POST", clear_left, {"expectedRevision": expected}, cookie),
                          409, marker)

        two = stored(request, left, cookie, second_text, rev1)
        rev2 = two["draft"]["revision"]
        assert rev2 != rev1
        read(request, left, cookie, two)
        no_disclosure(request("POST", clear_left, {"expectedRevision": rev1}, cookie), 409, marker)
        other = stored(request, right, cookie, "  \t\n", None)
        other_rev = other["draft"]["revision"]
        assert other_rev not in {rev1, rev2}

        pending = send("Generated separate stoppable run")
        start, status, stop = routes(second, pending["commandId"])
        initial = snapshot(request("POST", start, pending, cookie))
        assert initial["phase"] == "running"
        no_disclosure(request("PUT", right, {"text": first_text, "expectedRevision": other_rev},
                              cookie), 503, marker)
        no_disclosure(request("POST", clear_right, {"expectedRevision": other_rev}, cookie),
                      503, marker)
        snapshot(request("POST", stop, headers=cookie))
        wait(lambda: snapshot(request("GET", status, headers=cookie)),
             lambda run_status: run_status["phase"] == "stopped")
        read(request, right, cookie, other)
        assert expect(request("GET", path(first), headers=cookie), 200) == prior
        assert expect(request("GET", path(second), headers=cookie), 200) == prior_other
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog

    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        for method, route, body in operations:
            no_disclosure(request(method, route, body, cookie), 404, marker)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        read(request, left, cookie, two)
        read(request, right, cookie, other)
        assert expect(request("POST", DISPATCH, command("thread.archive", threadId=first),
                      cookie), 200) == {"sequence": 4}
        archived = expect(request("GET", left, headers=cookie), 200)
        rev3 = archived["draft"]["revision"]
        assert UUID(rev3).version == 4 and rev3 not in {rev1, rev2}
        assert archived["draft"]["text"] == second_text
        no_disclosure(request("PUT", left, {"text": first_text, "expectedRevision": rev3}, cookie),
                      409, marker)
        no_disclosure(request("POST", clear_left, {"expectedRevision": rev3}, cookie), 409, marker)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        read(request, left, cookie, archived)
        assert expect(request("POST", DISPATCH, command("thread.unarchive", threadId=first),
                      cookie), 200) == {"sequence": 5}
        restored = expect(request("GET", left, headers=cookie), 200)
        rev4 = restored["draft"]["revision"]
        assert UUID(rev4).version == 4 and rev4 not in {rev1, rev2, rev3}
        assert restored["draft"]["text"] == second_text
        no_disclosure(request("POST", clear_left, {"expectedRevision": rev3}, cookie), 409, marker)
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 5}

    if desktop is not None:
        private = (marker, rev4)
        probe_desktop(server, desktop, state, first, private, enabled=True, expected=True)
        probe_desktop(server, desktop, state, missing, private, enabled=True, expected=False)
        probe_desktop(server, desktop, state, first, private, enabled=False, expected=False)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        read(request, left, cookie, restored)
        assert expect(request("POST", clear_left, {"expectedRevision": rev4}, cookie), 204) is None
        read(request, left, cookie, EMPTY)
        stale_clear = {"expectedRevision": rev4}
        no_disclosure(request("POST", clear_left, stale_clear, cookie), 409, marker)
        assert expect(request("POST", clear_left, unset, cookie), 204) is None
        new = stored(request, left, cookie, first_text, None)
        rev5 = new["draft"]["revision"]
        assert rev5 not in {rev1, rev2, rev3, rev4}
        no_disclosure(request("POST", clear_left, stale_clear, cookie), 409, marker)
        assert expect(request("POST", clear_left, {"expectedRevision": rev5}, cookie), 204) is None
        read(request, left, cookie, EMPTY)
        read(request, right, cookie, other)
        assert expect(request("GET", path(first), headers=cookie), 200) == prior
        assert expect(request("GET", path(second), headers=cookie), 200) == prior_other
        assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 5}

    if desktop is not None:
        probe_desktop(server, desktop, state, first, private, enabled=True, expected=False)
        with launch(server, state, True) as (request, nonce, _):
            cookie = login(request, nonce, True)
            read(request, left, cookie, EMPTY)
            read(request, right, cookie, other)
            assert expect(request("GET", path(first), headers=cookie), 200) == prior
            assert expect(request("GET", path(second), headers=cookie), 200) == prior_other
            assert expect(request("GET", CATALOG, headers=cookie), 200) == {**catalog, "sequence": 5}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-composer-draft-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.desktop.resolve() if args.desktop else None)
    print("Unsent native drafts verified for privacy, revision guarded clear, archive and restart.")
