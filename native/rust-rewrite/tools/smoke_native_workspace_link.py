"""Verify the offline native project workspace link with generated state only."""

import argparse
import os
from pathlib import Path
import secrets
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import clean_env
from smoke_native_project_chat import CATALOG, DISPATCH, command, expect, launch, login, path, send

LINK = "--link-native-project-workspace"
WORKSPACE = "--native-project-workspace-path"
OK = "Linked the existing native project to a local workspace."


def verify_snapshot(state_server, state, before):
    with launch(state_server, state, True) as (request, nonce, _):
        cookie = login(request, nonce, True)
        catalog = expect(request("GET", CATALOG, headers=cookie), 200)
        expected_catalog, expected_turns = before
        assert catalog == expected_catalog, "Workspace linkage changed public metadata."
        for thread_id, history in expected_turns.items():
            assert expect(request("GET", path(thread_id), headers=cookie), 200) == history


def check(binary):
    binary = binary.resolve()
    with tempfile.TemporaryDirectory(prefix="t3-native-workspace-link-smoke-") as temp:
        root = Path(temp).resolve()
        state = root / "private-app-catalog"
        empty_state = root / "empty-app-catalog"
        alpha, beta = root / "generated alpha", root / "generated β"
        for directory in (state, empty_state, alpha, beta):
            directory.mkdir(mode=0o700)
        (beta / "nested").mkdir(mode=0o700)
        generated = {
            alpha / "alpha secret fixture.txt": f"alpha-sample-{secrets.token_hex(12)}\n",
            beta / "beta secret fixture.txt": f"beta-sample-{secrets.token_hex(12)}\n",
            beta / "nested" / "nested.txt": f"nested-sample-{secrets.token_hex(12)}\n",
        }
        for file, contents in generated.items():
            file.write_text(contents, encoding="utf-8")
        alias = root / "symlinked workspace"
        alias.symlink_to(beta, target_is_directory=True)
        inside_entries = {
            directory: {p.relative_to(directory).as_posix() for p in directory.rglob("*")}
            for directory in (alpha, beta)
        }

        projects = [str(uuid4()), str(uuid4())]
        threads = [str(uuid4()), str(uuid4())]
        missing_id = str(uuid4())
        with launch(binary, state, True) as (request, nonce, _):
            cookie = login(request, nonce, True)
            for project, thread in zip(projects, threads, strict=True):
                expect(request("POST", DISPATCH, command(
                    "project.create", projectId=project, title="Same generated title",
                ), cookie), 200)
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread,
                    title="Generated thread",
                ), cookie), 200)
                expect(request("POST", path(thread), send("Generated keep-this turn"), cookie), 200)
            catalog = expect(request("GET", CATALOG, headers=cookie), 200)
            histories = {
                thread: expect(request("GET", path(thread), headers=cookie), 200)
                for thread in threads
            }
        before = (catalog, histories)
        env = {**clean_env(), "TMPDIR": str(root)}
        output_private = [
            str(root), str(alpha), str(beta), str(alias), alpha.name, beta.name, alias.name,
            *projects, *threads, missing_id, *(item.name for item in generated),
            *(value.strip() for value in generated.values()),
        ]

        def no_leak(payload):
            assert not any(value in payload for value in output_private), "Workspace data leaked."
            assert not SECRET_SHAPE.search(payload), "A secret-shaped value leaked."

        def execute(args, should_link=False):
            code, stdout, stderr = run([binary, *args], env)
            no_leak(stdout + stderr)
            if should_link:
                assert code == 0 and stdout.splitlines() == [OK] and not stderr, (
                    "Expected the offline workspace link to succeed."
                )
            else:
                assert code != 0 and not stdout and stderr, (
                    "Invalid workspace link did not fail closed."
                )
            assert "Listening on" not in stdout + stderr, "Offline linking opened a server."

        def bind(project, workspace, catalog_state=state, success=False):
            execute([
                LINK, project, WORKSPACE, os.fspath(workspace), "--state-dir", catalog_state,
            ], should_link=success)

        first, second = projects
        bind(first, alpha, empty_state)
        assert not list(empty_state.iterdir()), "The link command initialized an unseeded catalog."
        bind(missing_id, alpha)
        bind(threads[0], alpha)
        for invalid in (
            root / "nonexistent-workspace",
            beta / "beta secret fixture.txt",
            alias,
            alias / "nested",
            f"{beta}/nested/..",
            "relative/generated",
        ):
            bind(second, invalid)
        execute([LINK, first, "--state-dir", state])
        execute([WORKSPACE, alpha, "--state-dir", state])
        execute([LINK, first, WORKSPACE, alpha])

        bind(first, alpha, success=True)
        # Test both identity guards after an ordinary service restart, before
        # an idempotent retry could accidentally recreate a missing link.
        verify_snapshot(binary, state, before)
        bind(first, beta)
        bind(second, alpha)
        bind(first, alpha, success=True)
        bind(second, beta, success=True)

        verify_snapshot(binary, state, before)
        bind(second, alpha)
        bind(first, beta)
        bind(second, beta, success=True)
        bind(first, alpha, success=True)
        verify_snapshot(binary, state, before)

        for directory, old_entries in inside_entries.items():
            assert {p.relative_to(directory).as_posix() for p in directory.rglob("*")} == old_entries
        assert alias.is_symlink() and alias.resolve() == beta
        for file, contents in generated.items():
            assert file.read_text(encoding="utf-8") == contents


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    check(parser.parse_args().server)
    print("Native workspace linking verified exact identity, restart, no disclosure and no file writes.")
