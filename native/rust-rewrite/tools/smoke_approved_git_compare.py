"""Verify approved Git byte comparison on a disposable Linux Git index."""

import argparse
import json
from pathlib import Path
import secrets
import tempfile

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_linked_git_index import git
from smoke_local_workspace import READY, TOKEN_ENV, assert_code, clean_env, listener, request
from smoke_native_projects import server as native_catalog

COMPARE = "/api/native-workspace/git-compare"
READ_ME = f"{COMPARE}?path=README.md"
NOTES = f"{COMPARE}?path=notes.md"
DESKTOP_OK = "Compared one approved file with its Git index entry."


def probe_desktop(server, desktop, area, workspace_address, token, approved, expected):
    state = area / "generated native metadata"
    state.mkdir(mode=0o700, exist_ok=True)
    with native_catalog(server, area, state, True) as (_, nonce, address):
        args = [
            desktop, "--server", address, "--check-native-projects", "--approved-files-server",
            f"http://{workspace_address}", "--approved-files-git-compare",
            "--check-native-approved-git-compare", approved,
        ]
        env = {**clean_env(), TOKEN_ENV: token, "TMPDIR": str(area),
               "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce}
        rc, out, err = run(args, env)
        assert not SECRET_SHAPE.search(out + err)
        assert not any(value in out + err for value in (str(area), approved, token, nonce))
        if expected:
            assert rc == 0 and out.splitlines() == [DESKTOP_OK] and not err
        else:
            assert rc != 0 and DESKTOP_OK not in out


def smoke(server, area, desktop=None):
    root, home = area / "generated repository", area / "isolated Git home"
    root.mkdir(mode=0o700)
    home.mkdir(mode=0o700)
    git(root, home, "init", "--quiet", "--initial-branch=main", "--template=")
    readme, notes, hidden = root / "README.md", root / "notes.md", root / "unapproved.md"
    original = "generated-approved-" + secrets.token_hex(12)
    other = "generated-different-" + secrets.token_hex(12)
    outside = area / "outside-generated-target.txt"
    outside_data = "generated-outside-" + secrets.token_hex(12)
    outside.write_text(outside_data, encoding="utf-8")
    readme.write_bytes((original + "\n").encode())
    notes.write_text("Generated untracked notes.\n", encoding="utf-8")
    hidden.write_text("Generated tracked but unapproved.\n", encoding="utf-8")
    git(root, home, "add", "--", "README.md", "unapproved.md")
    index = root / ".git/index"
    assert index.read_bytes()[:8] == b"DIRC\0\0\0\x02"

    token = secrets.token_hex(32)
    env = {**clean_env(), TOKEN_ENV: token, "TMPDIR": str(area)}
    base = [str(server), "--listen", "127.0.0.1:0", "--workspace-root", str(root),
            "--workspace-file", "README.md", "--workspace-file", "notes.md"]

    with listener(base, env, READY, token, root) as address:
        headers = {"Origin": f"http://{address}", "Authorization": f"Bearer {token}"}
        result = request(address, READ_ME, token, root, headers)
        assert_code(result, 404)
        assert not result[2]
        if desktop:
            probe_desktop(server, desktop, area, address, token, "README.md", False)

    with listener([*base, "--workspace-git-compare"], env, READY, token, root) as address:
        origin = f"http://{address}"
        authorization = f"Bearer {token}"
        headers = {"Origin": origin, "Authorization": authorization}

        def call(route, auth=headers):
            result = request(address, route, token, root, auth)
            _, response_headers, raw = result
            assert response_headers.get("Cache-Control") == "private, no-store"
            assert response_headers.get("Access-Control-Allow-Origin") is None
            assert not any(v.encode() in raw for v in (
                str(area), original, other, outside_data, "README.md", "notes.md", "unapproved.md",
            ))
            return result

        def compare(route, expected):
            result = call(route)
            assert_code(result, 200)
            assert json.loads(result[2]) == {"comparison": expected}

        def denied(route, status, auth=headers):
            result = call(route, auth)
            assert_code(result, status)
            assert not result[2]

        denied(READ_ME, 401, {"Origin": origin})
        denied(READ_ME, 401, {"Origin": origin, "Authorization": f"Bearer {secrets.token_hex(32)}"})
        denied(READ_ME, 403, {"Authorization": authorization})
        for wrong in ({"Origin": "http://other.invalid"}, {"Host": "other.invalid"},
                      {"Cookie": "forbidden=even-with-valid-bearer"}):
            denied(READ_ME, 403, {**headers, **wrong})
        for invalid in (COMPARE, f"{COMPARE}?path=", f"{READ_ME}&path=notes.md",
                        f"{READ_ME}&extra=1", f"{COMPARE}?path=%FF"):
            denied(invalid, 400)
        denied(f"{COMPARE}?path=unapproved.md", 404)

        compare(READ_ME, "matches")
        compare(NOTES, "not_indexed")
        readme.write_bytes((other + "\n").encode())
        compare(READ_ME, "different")
        # No Git config, filter, line-ending conversion or normalized diff.
        readme.write_bytes((original + "\r\n").encode())
        compare(READ_ME, "different")
        readme.write_bytes((original + "\n").encode())
        compare(READ_ME, "matches")

        # An index symlink entry remains unsupported, even if the current
        # approved worktree object has already become an ordinary text file.
        notes.unlink()
        notes.symlink_to(outside)
        git(root, home, "add", "--", "notes.md")
        notes.unlink()
        notes.write_text("Generated replacement notes.\n", encoding="utf-8")
        compare(NOTES, "unsupported")
        real_index = index.read_bytes()

        generated_target = area / "outside-generated-index"
        generated_target.write_bytes(real_index)
        index.unlink()
        index.symlink_to(generated_target)
        denied(READ_ME, 422)
        index.unlink()
        index.write_bytes(b"generated invalid index")
        denied(READ_ME, 422)
        index.write_bytes(real_index)
        compare(READ_ME, "matches")
        assert outside.read_text(encoding="utf-8") == outside_data
        assert generated_target.read_bytes() == real_index
        if desktop:
            probe_desktop(server, desktop, area, address, token, "README.md", True)
            probe_desktop(server, desktop, area, address, token, "unapproved.md", False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-approved-git-compare-smoke-") as temp:
        smoke(args.server.resolve(), Path(temp).resolve(),
              args.desktop.resolve() if args.desktop else None)
    print("Approved Git byte comparison verified over its separate loopback listener.")
