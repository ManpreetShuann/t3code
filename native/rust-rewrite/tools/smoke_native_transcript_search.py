"""Verify authenticated search of completed synthetic Preview messages only."""

import argparse
import json
from pathlib import Path
import secrets
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import clean_env
from smoke_native_composer_draft import draft_path, raw_rejected, stored
from smoke_native_project_chat import CATALOG, DISPATCH, REPLY_PREFIX, command, expect, launch, login, path, send
from smoke_native_project_runs import routes, snapshot, wait

SEARCH = f"{CATALOG}/search-transcript"
DESKTOP_OK = "Searched completed Preview messages."
FIELDS = {
    "projectId", "threadId", "projectTitle", "threadTitle", "commandId",
    "ordinal", "role", "archived", "snippet",
}
EMPTY = {"hits": [], "truncated": False}


def query(text, archived=False):
    return {"query": text, "includeArchived": archived}


def search(request, cookie, term, archived=False):
    result = expect(request("POST", SEARCH, query(term, archived), cookie), 200)
    assert set(result) == {"hits", "truncated"} and type(result["truncated"]) is bool
    assert len(result["hits"]) <= 24
    for hit in result["hits"]:
        assert set(hit) == FIELDS
        assert hit["role"] in {"user", "assistant"}
        assert type(hit["ordinal"]) is int and hit["ordinal"] > 0
        assert type(hit["archived"]) is bool and isinstance(hit["snippet"], str)
        assert 0 < len(hit["snippet"]) <= 192
        assert term.strip().casefold() in hit["snippet"].casefold()
    return result


def rejected(response, status, *private):
    value = expect(response, status)
    wire = json.dumps(value, ensure_ascii=False)
    assert all(value not in wire for value in private)


def append(request, cookie, thread, text):
    payload = send(text)
    turn = expect(request("POST", path(thread), payload, cookie), 200)
    assert turn["commandId"] == payload["commandId"] and turn["text"] == text
    return payload["commandId"]


def probe_desktop(server, desktop, state, term, private):
    with launch(server, state, True) as (_, nonce, address):
        rc, out, err = run([
            desktop, "--server", address, "--check-native-projects",
            "--check-native-project-transcript-search", term,
        ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)})
        assert rc == 0 and out.splitlines() == [DESKTOP_OK] and not err
        assert not SECRET_SHAPE.search(out) and not any(value in out for value in (
            nonce, term, str(state), *private,
        ))


def smoke(server, state, desktop):
    left, right = (str(uuid4()) for _ in range(2))
    first, sibling, archived, draft_only, capped, running = (str(uuid4()) for _ in range(6))
    project_titles = {left: "Generated Left project", right: "Generated Right project"}
    labels = {
        first: (left, "Generated first"),
        sibling: (right, "Generated sibling"),
        archived: (left, "Generated to archive"),
        draft_only: (right, "Named Needle-Café but with only an unsent draft"),
        capped: (left, "Generated capped result thread"),
        running: (right, "Generated running fixture"),
    }
    short = "Before Needle-Café after"
    needle = "needle-café"
    draft_secret = "generated-draft-only-" + secrets.token_hex(12)
    leaked_query = "generated-private-query-" + secrets.token_hex(12)
    active_text = "generated-active-cut-" + secrets.token_hex(12)
    private = (leaked_query, draft_secret, *project_titles.values(),
               *(item[1] for item in labels.values()), short)

    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        for project, title in project_titles.items():
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title=title,
            ), cookie), 200)
        for thread, (project, title) in labels.items():
            expect(request("POST", DISPATCH, command(
                "thread.create", projectId=project, threadId=thread, title=title,
            ), cookie), 200)
        rejected(request("POST", SEARCH, query(leaked_query), cookie), 404, *private)

    with launch(server, state, True) as (request, nonce, address):
        rejected(request("POST", SEARCH, query(leaked_query)), 401, *private)
        cookie = login(request, nonce, True)
        for wrong in (
            {"Origin": None}, {"Origin": f"http://{address}/"},
            {"Origin": "http://elsewhere.invalid"}, {"Host": "elsewhere.invalid"},
        ):
            rejected(request("POST", SEARCH, query(leaked_query), {**cookie, **wrong}), 403,
                     *private)
        for method in ("GET", "HEAD", "PUT"):
            expect(request(method, SEARCH, headers=cookie), 405)
        rejected(request("POST", f"{SEARCH}?q=unused", query(leaked_query), cookie), 400, *private)
        for invalid in (
            {}, {"query": leaked_query}, {"includeArchived": False}, query(leaked_query, None),
            query(leaked_query, "false"), query("   "), query("é"), query("😀"),
            query("é" * 65), query("bad\x00control"), query("bad\u202econtrol"),
            {**query(leaked_query), "includeDraft": True},
        ):
            rejected(request("POST", SEARCH, invalid, cookie), 400, *private)
        rejected(request("POST", SEARCH, query("x" * 1030), cookie), 413, *private)
        raw_rejected(address, "POST", SEARCH, cookie,
                     b'{"query":"left","query":"right","includeArchived":false}', leaked_query)
        raw_rejected(address, "POST", SEARCH, cookie,
                     b'{"query":"left","includeArchived":false,"includeArchived":false}',
                     leaked_query)
        assert search(request, cookie, needle) == EMPTY
        assert search(request, cookie, "é" * 64) == EMPTY

        first_old = append(request, cookie, first, short)
        long_form = "A" * 222 + " Needle-Café " + "B" * 222
        first_new = append(request, cookie, first, long_form)
        second = append(request, cookie, sibling, "Mixed case: nEeDlE-cAfÉ punctuation _%. Straße.")
        other = append(request, cookie, archived, "Generated archived Needle-Café.")
        stored(request, draft_path(draft_only), cookie, draft_secret, None)
        initial = search(request, cookie, "  NEEDLE-CAFÉ  ")
        assert initial == search(request, cookie, needle)
        assert initial["truncated"] is False and len(initial["hits"]) == 8
        expected = {
            (first, first_old): 1, (first, first_new): 2,
            (sibling, second): 1, (archived, other): 1,
        }
        assert {(hit["threadId"], hit["commandId"], hit["ordinal"]) for hit in initial["hits"]} == {
            (*key, value) for key, value in expected.items()
        }
        for hit in initial["hits"]:
            project, label = labels[hit["threadId"]]
            assert hit["projectId"] == project
            assert hit["projectTitle"] == project_titles[project] and hit["threadTitle"] == label
            assert not hit["archived"]
        for thread, cmd in expected:
            assert {hit["role"] for hit in initial["hits"]
                    if hit["threadId"] == thread and hit["commandId"] == cmd} == {"user", "assistant"}
        assert [hit["threadId"] for hit in initial["hits"]] == [first] * 4 + [archived] * 2 + [sibling] * 2
        assert [hit["role"] for hit in initial["hits"]] == ["user", "assistant"] * 4
        assert [hit["ordinal"] for hit in initial["hits"] if hit["threadId"] == first] == [2, 2, 1, 1]
        assert all(len(hit["snippet"]) < len(long_form)
                   for hit in initial["hits"] if hit["commandId"] == first_new)
        assert search(request, cookie, draft_secret) == EMPTY
        literal = search(request, cookie, "_%")
        assert len(literal["hits"]) == 2 and {h["commandId"] for h in literal["hits"]} == {second}
        folded = search(request, cookie, "STRASSE")
        assert len(folded["hits"]) == 2 and {h["commandId"] for h in folded["hits"]} == {second}
        assert search(request, cookie, leaked_query) == EMPTY

        expect(request("POST", DISPATCH, command("thread.archive", threadId=archived), cookie), 200)
        visible = search(request, cookie, needle)
        both = search(request, cookie, needle, True)
        assert len(visible["hits"]) == 6 and all(not hit["archived"] for hit in visible["hits"])
        assert both["hits"][:6] == visible["hits"]
        assert len(both["hits"]) == 8
        assert all(hit["threadId"] == archived and hit["archived"] for hit in both["hits"][6:])
        assert search(request, cookie, draft_secret, True) == EMPTY

        # A known live ACP prefix must not add an extra stored assistant hit,
        # nor should its unsaved user prompt be returned before the commit.
        prefix_hits = search(request, cookie, REPLY_PREFIX.strip())
        pending = send(active_text)
        start, status, _ = routes(running, pending["commandId"])
        snapshot(request("POST", start, pending, cookie))
        read_status = lambda: snapshot(request("GET", status, headers=cookie))
        wait(read_status, lambda row: row["phase"] == "running" and row["text"] == REPLY_PREFIX)
        assert search(request, cookie, active_text, True) == EMPTY
        assert search(request, cookie, REPLY_PREFIX.strip()) == prefix_hits
        assert read_status()["phase"] == "running"
        wait(read_status, lambda row: row["phase"] == "completed")
        completed = search(request, cookie, active_text, True)
        assert len(completed["hits"]) == 2
        assert {hit["commandId"] for hit in completed["hits"]} == {pending["commandId"]}
        assert {hit["role"] for hit in completed["hits"]} == {"user", "assistant"}

        for index in range(13):
            subset = " only-twelve-cut." if index else ""
            append(request, cookie, capped, f"Generated cap exact-cap-cut {index:02d}.{subset}")
        cut = search(request, cookie, "exact-cap-cut")
        assert cut["truncated"] is True and len(cut["hits"]) == 24
        assert {hit["threadId"] for hit in cut["hits"]} == {capped}
        assert [hit["ordinal"] for hit in cut["hits"]] == [
            ordinal for ordinal in range(13, 1, -1) for _ in range(2)
        ]
        exactly_full = search(request, cookie, "only-twelve-cut")
        assert exactly_full["truncated"] is False and len(exactly_full["hits"]) == 24
        before = expect(request("GET", CATALOG, headers=cookie), 200)
        before_history = {thread: expect(request("GET", path(thread), headers=cookie), 200)
                          for thread in labels}
        assert search(request, cookie, needle, True) == both
        assert expect(request("GET", CATALOG, headers=cookie), 200) == before

    with launch(server, state, False) as (request, nonce, _):
        cookie = login(request, nonce, False)
        rejected(request("POST", SEARCH, query(leaked_query, True), cookie), 404, *private)

    if desktop is not None:
        probe_desktop(server, desktop, state, needle, private)

    with launch(server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        assert search(request, cookie, needle) == visible
        assert search(request, cookie, needle, True) == both
        assert search(request, cookie, active_text, True) == completed
        assert search(request, cookie, draft_secret, True) == EMPTY
        assert search(request, cookie, "exact-cap-cut") == cut
        assert expect(request("GET", CATALOG, headers=cookie), 200) == before
        assert {thread: expect(request("GET", path(thread), headers=cookie), 200)
                for thread in labels} == before_history


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-transcript-search-smoke-") as temp:
        state = Path(temp).resolve() / "catalog"
        state.mkdir(mode=0o700)
        smoke(args.server.resolve(), state, args.desktop.resolve() if args.desktop else None)
    print("Native saved transcript search verified through bounds, archive, live exclusion and restart.")
