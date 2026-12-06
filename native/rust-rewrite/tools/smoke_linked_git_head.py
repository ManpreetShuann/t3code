"""Check separately authorized HEAD-only reads for generated linked projects."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import secrets
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import run
from smoke_linked_git_index import git
from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, command, expect, sign_in
from smoke_native_workspace_link import LINK, OK, WORKSPACE

BRANCH = "feature/preview-head"
REPLACEMENT = "replacement-must-not-be-read"
DETACHED = "a29c1e044fec23671adb093acffb124ba3fc210e"
HEAD_BYTES = f"ref: refs/heads/{BRANCH}\n".encode("ascii")


def route(project):
    return f"{CATALOG}/projects/{project}/git-head"


@contextmanager
def server(binary, state, *, enabled, private):
    nonce = secrets.token_hex(32)
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    args = [str(binary), "--listen", "127.0.0.1:0", "--state-dir", str(state),
            "--native-project-metadata"]
    if enabled:
        args.append("--enable-project-git-head")
    with listener(args, env, DEFAULT_READY, nonce, state) as address:
        def request(method, uri, body=None, headers=None):
            actual = {"Origin": f"http://{address}"}
            if body is not None:
                actual["Content-Type"] = "application/json"
            for key, value in (headers or {}).items():
                if value is None:
                    actual.pop(key, None)
                else:
                    actual[key] = value
            encoded = json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=4)) as connection:
                connection.request(method, uri, body=encoded, headers=actual)
                response = connection.getresponse()
                raw = response.read(32_769)
                assert len(raw) <= 32_768
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                assert not any(value.encode() in raw for value in (nonce, DETACHED, *private))
                if response.status != 200:
                    assert BRANCH.encode() not in raw
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, address


def error(response, status, code):
    assert expect(response, status) == {"code": code}


def offline_link(binary, area, state, project, workspace):
    rc, out, err = run([
        binary, LINK, project, WORKSPACE, workspace, "--state-dir", state,
    ], {**clean_env(), "TMPDIR": str(area)})
    assert rc == 0 and out.splitlines() == [OK] and not err


def check(binary, desktop, area):
    state, root, unrelated = (area / name for name in (
        "private catalog", "generated linked directory", "generated unlinked directory",
    ))
    state.mkdir(mode=0o700)
    for folder in (root, unrelated):
        (folder / ".git").mkdir(mode=0o700, parents=True)
    head = root / ".git/HEAD"
    head.write_bytes(HEAD_BYTES)
    unrelated_head = unrelated / ".git/HEAD"
    unrelated_bytes = b"ref: refs/heads/unlinked-must-not-be-read\n"
    unrelated_head.write_bytes(unrelated_bytes)
    outside = area / "outside generated HEAD"
    outside.write_bytes(HEAD_BYTES)

    private = (str(area), root.name, unrelated.name, outside.name,
               "unlinked-must-not-be-read", REPLACEMENT)
    project, missing, unbound = (str(uuid4()) for _ in range(3))
    endpoint = route(project)
    with server(binary, state, enabled=False, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        for project_id in (project, unbound):
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project_id, title="Generated linked Git HEAD project",
            ), cookie), 200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        assert catalog["sequence"] == 2

    offline_link(binary, area, state, project, root)
    with server(binary, state, enabled=False, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        error(request("GET", endpoint, headers=cookie), 404, "metadata_unavailable")

    with server(binary, state, enabled=True, private=private) as (request, nonce, address):
        error(request("GET", endpoint), 401, "unauthorized")
        cookie = sign_in(request, nonce, True)
        for invalid in (
            {"Origin": None}, {"Origin": "http://outside.invalid"},
            {"Origin": f"http://{address}/"}, {"Host": "outside.invalid"},
        ):
            error(request("GET", endpoint, headers={**cookie, **invalid}), 403, "forbidden")
        for bad in (route("not-a-uuid"), f"{endpoint}?ref=HEAD"):
            error(request("GET", bad, headers=cookie), 400, "invalid_metadata_request")
        for project_id in (unbound, missing):
            error(request("GET", route(project_id), headers=cookie), 404, "metadata_not_found")
        for method in ("HEAD", "POST"):
            assert expect(request(method, endpoint, headers=cookie), 405) is None

        assert expect(request("GET", endpoint, headers=cookie), 200) == {"branch": BRANCH}
        assert sorted(p.name for p in (root / ".git").iterdir()) == ["HEAD"]
        head.write_text(DETACHED + "\n", encoding="ascii")
        assert expect(request("GET", endpoint, headers=cookie), 200) == {"branch": None}

        for invalid in (
            b"", b"ref: refs/tags/not-a-branch\n",
            b"ref: refs/heads/incomplete//name\n", b"not a generated HEAD\n", b"x" * 8193,
        ):
            head.write_bytes(invalid)
            error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        head.unlink()
        error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        head.symlink_to(outside)
        error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        head.unlink()
        head.hardlink_to(outside)
        error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        head.unlink()
        os.mkfifo(head, mode=0o600)
        error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        head.unlink()
        head.write_bytes(HEAD_BYTES)
        assert expect(request("GET", endpoint, headers=cookie), 200) == {"branch": BRANCH}
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog

    # Same-path replacement with a valid HEAD must fail after process restart.
    held = area / "retained original inode"
    original_identity = (root.stat().st_dev, root.stat().st_ino)
    root.rename(held)
    (root / ".git").mkdir(mode=0o700, parents=True)
    replacement = f"ref: refs/heads/{REPLACEMENT}\n".encode("ascii")
    head.write_bytes(replacement)
    assert (root.stat().st_dev, root.stat().st_ino) != original_identity
    with server(binary, state, enabled=True, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        error(request("GET", endpoint, headers=cookie), 503, "git_head_unavailable")
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog
        assert head.read_bytes() == replacement

    replacement_root = area / "preserved replacement directory"
    root.rename(replacement_root)
    held.rename(root)
    assert (root.stat().st_dev, root.stat().st_ino) == original_identity
    with server(binary, state, enabled=True, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert expect(request("GET", endpoint, headers=cookie), 200) == {"branch": BRANCH}
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog

    if desktop:
        # Each process gets its own one-use bootstrap and prints only a static marker.
        with server(binary, state, enabled=True, private=private) as (_, nonce, address):
            rc, out, err = run([
                desktop, "--server", address, "--check-native-projects",
                "--check-native-project-git-head", project,
            ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(area)})
            assert (rc, out.splitlines(), err) == (
                0, ["Loaded the linked project Git HEAD without printing its value."], "",
            )
        with server(binary, state, enabled=False, private=private) as (_, nonce, address):
            rc, out, err = run([
                desktop, "--server", address, "--check-native-projects",
                "--check-native-project-git-head", project,
            ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(area)})
            assert rc != 0 and not out
            assert not any(secret in err for secret in (project, BRANCH, DETACHED, nonce, *private))

    assert head.read_bytes() == outside.read_bytes() == HEAD_BYTES
    assert unrelated_head.read_bytes() == unrelated_bytes
    assert (replacement_root / ".git/HEAD").read_bytes() == replacement


def check_branch_changes(binary, area):
    state, repo, home = (area / name for name in (
        "branch-transition catalog", "disposable Git repository", "isolated Git home",
    ))
    for directory in (state, repo, home):
        directory.mkdir(mode=0o700)
    branch, renamed = "feature/transition", "feature/renamed"
    git(repo, home, "init", "--quiet", "--initial-branch=main", "--template=")
    git(repo, home, "-c", "user.name=Generated smoke", "-c", "user.email=smoke@example.invalid",
        "commit", "--quiet", "--allow-empty", "--no-gpg-sign", "-m", "Disposable Git HEAD")
    oid = git(repo, home, "rev-parse", "HEAD").decode("ascii").strip()
    private = (str(area), repo.name, home.name, oid)
    project = str(uuid4())
    endpoint = route(project)
    with server(binary, state, enabled=False, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated branch transition project",
        ), cookie), 200)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)

    offline_link(binary, area, state, project, repo)
    head = repo / ".git/HEAD"

    def assert_head(request, cookie, expected, expected_bytes):
        assert head.read_bytes() == expected_bytes
        assert expect(request("GET", endpoint, headers=cookie), 200) == {"branch": expected}
        assert head.read_bytes() == expected_bytes
        assert expect(request("GET", CATALOG, headers=cookie), 200) == catalog

    with server(binary, state, enabled=True, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert_head(request, cookie, "main", b"ref: refs/heads/main\n")
        git(repo, home, "switch", "--quiet", "-c", branch)
        assert_head(request, cookie, branch, f"ref: refs/heads/{branch}\n".encode("ascii"))
        git(repo, home, "branch", "-m", renamed)
        assert_head(request, cookie, renamed, f"ref: refs/heads/{renamed}\n".encode("ascii"))
        git(repo, home, "switch", "--quiet", "--detach", oid)
        assert_head(request, cookie, None, f"{oid}\n".encode("ascii"))
        git(repo, home, "switch", "--quiet", "main")
        assert_head(request, cookie, "main", b"ref: refs/heads/main\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-linked-git-head-smoke-") as temp:
        check(args.server.resolve(), args.desktop.resolve() if args.desktop else None, Path(temp).resolve())
        check_branch_changes(args.server.resolve(), Path(temp).resolve())
    print("Linked Git HEAD verified: branch switches, rename, detached HEAD, restart and inode replacement.")
