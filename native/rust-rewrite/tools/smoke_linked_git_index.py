"""Check the linked-project, index-only Git preview on generated repositories."""

import argparse
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import DEFAULT_READY, clean_env, listener
from smoke_native_projects import CATALOG, DISPATCH, command, expect, sign_in

GIT = "/usr/bin/git"
READY = "Loaded the linked project Git index without reading worktree files."
LINKED = "Linked the existing native project to a local workspace."
RESPONSE_CAP = 32_768
MODE_PATHS = {
    "README.md": ("100644", False),
    "docs/notes with spaces.md": ("100644", False),
    "bin/generated-executable.sh": ("100755", True),
}


def index_route(project):
    return f"{CATALOG}/projects/{project}/git-index"


def git(repo, home, *args):
    # Start with no caller Git, shell, hook, or credential settings; its only
    # repository is generated just below a private temporary test directory.
    env = {
        "HOME": str(home), "XDG_CONFIG_HOME": str(home), "TMPDIR": str(home),
        "PATH": "/usr/bin:/bin", "LC_ALL": "C", "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_TERMINAL_PROMPT": "0",
    }
    result = subprocess.run(
        [GIT, "-c", "core.hooksPath=/dev/null", "-c", "core.fileMode=true",
         "-c", "index.version=2", *args],
        cwd=repo, env=env, capture_output=True, check=False, timeout=8,
    )
    assert result.returncode == 0, "Could not build the generated Git index."
    return result.stdout


def expected_entries(repo, home, tracked):
    rows = []
    for line in git(repo, home, "ls-files", "--stage", "-z").decode().split("\0"):
        if not line:
            continue
        stat, name = line.split("\t", 1)
        mode, _, stage = stat.split()
        rows.append({"path": name, "stage": int(stage), "mode": mode})
    assert {row["path"]: row["mode"] for row in rows} == tracked
    assert all(row["stage"] == 0 for row in rows)
    return rows


@contextmanager
def launch(server, state, *, enabled, private):
    nonce = secrets.token_hex(32)
    env = {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(state.parent)}
    args = [str(server), "--listen", "127.0.0.1:0", "--state-dir", str(state),
            "--native-project-metadata"]
    if enabled:
        args.append("--enable-project-git-index")
    with listener(args, env, DEFAULT_READY, nonce, state) as address:
        def request(method, path, body=None, headers=None):
            actual = {"Origin": f"http://{address}"}
            if body is not None:
                actual["Content-Type"] = "application/json"
            for key, value in (headers or {}).items():
                if value is None:
                    actual.pop(key, None)
                else:
                    actual[key] = value
            encoded = json.dumps(body) if body is not None else None
            with closing(http.client.HTTPConnection(address, timeout=4)) as conn:
                conn.request(method, path, body=encoded, headers=actual)
                response = conn.getresponse()
                raw = response.read(RESPONSE_CAP + 1)
                assert len(raw) <= RESPONSE_CAP, "Git index response exceeded its test cap."
                assert not any(value.encode() in raw for value in (nonce, *private)), (
                    "Server disclosed a generated root or worktree detail."
                )
                assert response.getheader("Cache-Control") == "private, no-store"
                assert response.getheader("Access-Control-Allow-Origin") is None
                return response.status, json.loads(raw) if raw else None, response.headers

        yield request, nonce, address


def assert_error(result, status, code):
    assert expect(result, status) == {"code": code}


def check(server, desktop, root):
    state, repo, home, unrelated = [
        root / name for name in ("private-catalog", "linked generated repo", "git-home", "unbound")
    ]
    for directory in (state, repo, home, unrelated):
        directory.mkdir(mode=0o700)
    git(repo, home, "init", "--quiet", "--initial-branch=main", "--template=")
    generated = {
        repo / name: f"generated-private-value-{secrets.token_hex(12)}\n"
        for name in (*MODE_PATHS, "untracked private notes.txt")
    }
    other_file = unrelated / "never linked test file.md"
    generated[other_file] = f"generated-unlinked-value-{secrets.token_hex(12)}\n"
    outside = root / "separate generated file.md"
    generated[outside] = f"generated-symlink-target-{secrets.token_hex(12)}\n"
    for file, content in generated.items():
        file.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        file.write_text(content, encoding="utf-8")
    for name, (_, executable) in MODE_PATHS.items():
        if executable:
            (repo / name).chmod(0o700)
    git(repo, home, "add", "--", *MODE_PATHS)
    expected = expected_entries(repo, home, {name: mode for name, (mode, _) in MODE_PATHS.items()})
    assert (repo / ".git/index").read_bytes()[:8] == b"DIRC\0\0\0\x02"

    private = (
        str(root), repo.name, generated[outside].strip(), other_file.name,
        "untracked private notes.txt", *(v.strip() for v in generated.values()),
    )
    project, unbound, missing = (str(uuid4()) for _ in range(3))
    with launch(server, state, enabled=False, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        for project_id in (project, unbound):
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project_id, title="Generated linked index project",
            ), cookie), 200)
        initial = expect(request("GET", CATALOG, headers=cookie), 200)
        assert_error(request("GET", index_route(project), headers=cookie), 404,
                     "metadata_unavailable")

    env = {**clean_env(), "TMPDIR": str(root)}
    rc, stdout, stderr = run([
        server, "--link-native-project-workspace", project, "--native-project-workspace-path", repo,
        "--state-dir", state,
    ], env)
    assert rc == 0 and stdout.splitlines() == [LINKED] and not stderr
    assert str(root) not in stdout + stderr

    with launch(server, state, enabled=False, private=private) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        assert_error(request("GET", index_route(project), headers=cookie), 404,
                     "metadata_unavailable")

    with launch(server, state, enabled=True, private=private) as (request, nonce, _):
        route = index_route(project)
        assert_error(request("GET", route), 401, "unauthorized")
        cookie = sign_in(request, nonce, True)
        for incorrect in (
            {"Origin": None}, {"Origin": "http://other.invalid"}, {"Host": "other.invalid"},
        ):
            assert_error(request("GET", route, headers={**cookie, **incorrect}), 403, "forbidden")
        for invalid in (index_route("not-a-uuid"), f"{route}?path=README.md"):
            assert_error(request("GET", invalid, headers=cookie), 400, "invalid_metadata_request")
        for method in ("HEAD", "POST"):
            assert expect(request(method, route, headers=cookie), 405) is None
        for project_id in (unbound, missing):
            assert_error(request("GET", index_route(project_id), headers=cookie), 404,
                         "metadata_not_found")

        wanted = {"entries": expected, "truncated": False}
        assert expect(request("GET", route, headers=cookie), 200) == wanted
        assert expect(request("GET", CATALOG, headers=cookie), 200) == initial

        control = repo / ".git"
        index = control / "index"
        original_index = index.read_bytes()
        config = control / "config"
        original_config = config.read_bytes()
        redirected_config = root / "generated-unusable-config"
        redirected_config.write_text("a generated file that is not a Git config\n", encoding="utf-8")
        config.unlink()
        config.symlink_to(redirected_config)

        # Neither repo config nor any worktree file may be read on this
        # endpoint. Changing both into links must not change returned index data.
        hidden_worktree = repo / "README.md"
        hidden_worktree.unlink()
        hidden_worktree.symlink_to(outside)
        assert expect(request("GET", route, headers=cookie), 200) == wanted
        assert config.is_symlink() and hidden_worktree.is_symlink()

        # Do not follow the index itself, even when an exact valid index
        # exists at the generated link target.
        other_index = root / "generated-replacement-index"
        shutil.copyfile(index, other_index)
        index.unlink()
        index.symlink_to(other_index)
        assert_error(request("GET", route, headers=cookie), 503, "git_index_unavailable")
        index.unlink()
        index.write_bytes(b"not a valid generated index")
        assert_error(request("GET", route, headers=cookie), 503, "git_index_unavailable")
        index.write_bytes(original_index)
        assert expect(request("GET", route, headers=cookie), 200) == wanted
        assert expect(request("GET", CATALOG, headers=cookie), 200) == initial

        config.unlink()
        config.write_bytes(original_config)
        hidden_worktree.unlink()
        hidden_worktree.write_text(generated[hidden_worktree], encoding="utf-8")

        # Exercise the real response row bound, not an oversized hand-built
        # index. Git lists all entries; the preview must return its exact prefix.
        overflow = repo / "overflow"
        overflow.mkdir(mode=0o700)
        staged = {f"overflow/generated-{n:03d}.md": "100644" for n in range(130)}
        for name in staged:
            (repo / name).write_text("additional generated index entry\n", encoding="utf-8")
        git(repo, home, "add", "--", "overflow")
        mode_map = {name: mode for name, (mode, _) in MODE_PATHS.items()}
        over_bound = expected_entries(repo, home, {**mode_map, **staged})
        assert expect(request("GET", route, headers=cookie), 200) == {
            "entries": over_bound[:128], "truncated": True,
        }
        index.write_bytes(original_index)

    if desktop:
        with launch(server, state, enabled=True, private=private) as (_, nonce, address):
            rc, out, err = run([
                desktop, "--server", address, "--check-native-projects",
                "--check-native-project-git-index", project,
            ], {**env, "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce})
            assert rc == 0 and out.splitlines() == [READY] and not err
            assert not SECRET_SHAPE.search(out) and not any(v in out for v in (
                project, *MODE_PATHS, *private,
            ))
    for file, content in generated.items():
        assert file.read_text(encoding="utf-8") == content


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-linked-git-index-smoke-") as temp:
        check(args.server.resolve(), args.desktop.resolve() if args.desktop else None,
              Path(temp).resolve())
    print("Linked project Git index verified on authenticated generated state without worktree reads.")
