"""Check native project launcher Files isolation with disposable Linux fixtures."""

import argparse
import json
import os
from pathlib import Path
import secrets
import shlex
import sys
import tempfile
from urllib.parse import quote
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import PREVIEW, TOKEN_ENV, TREE, clean_env, request
from smoke_native_project_chat import CATALOG, DISPATCH, command, expect, launch, login, path, send

MARKER = "Read launch-approved Files alongside native projects."
BANNER = "Approved files are a separate, read-only preview."
CATALOG_OK = "Loaded native project and thread metadata."
SYNTHETIC_OK = "Native synthetic project streaming and Stop verified."
APPROVED = "src/approved source.rs"
SECOND = "docs/approved-notes.md"
OMITTED = "src/private-only.txt"
NONCE_ENV = "T3_NATIVE_DESKTOP_BOOTSTRAP"
REAL_DESKTOP = "T3_SMOKE_REAL_DESKTOP"
CONFIG = "T3_SMOKE_FILES_CONFIG"
IGNORED_ENV = (
    "T3_NATIVE_DESKTOP_READINESS_SECRET", "T3_NATIVE_TEST_ACP_CHAT",
    "T3_NATIVE_TEST_PROVIDER_CATALOG", "T3_NATIVE_TEST_KEYBINDINGS",
    "project", "file", "nonce", "workspace_bearer",
)


def probe_desktop(argv):
    """Observe exact launcher wiring, then run the real, unchanged Rust entry point."""
    config = json.loads(Path(os.environ[CONFIG]).read_text(encoding="utf-8"))
    nonce = os.environ[NONCE_ENV]
    assert is_credential(nonce) and nonce != config["inherited_nonce"]
    assert not any(name in os.environ for name in IGNORED_ENV)
    metadata = argv[argv.index("--server") + 1]
    assert metadata.startswith("127.0.0.1:")
    assert config["mode"] in argv
    for legacy in ("--test-thread", "--print-test-thread", "--check-approved-files-chat"):
        assert legacy not in argv
    if config["files"]:
        origin = argv[argv.index("--approved-files-server") + 1]
        assert origin.startswith("http://127.0.0.1:")
        workspace = origin.removeprefix("http://")
        token = os.environ[TOKEN_ENV]
        assert workspace != metadata and is_credential(token) and token != nonce
        assert token != config["inherited_bearer"]
        root = Path(config["root"])
        same_origin = {"Origin": origin}
        authorized = {**same_origin, "Authorization": f"Bearer {token}"}
        assert request(workspace, TREE, token, root, same_origin)[0] == 401
        wrong_token = {**same_origin, "Authorization": f"Bearer {nonce}"}
        assert request(workspace, TREE, token, root, wrong_token)[0] == 401
        wrong_origin = {**authorized, "Origin": f"http://{metadata}"}
        assert request(workspace, TREE, token, root, wrong_origin)[0] == 403
        assert request(workspace, CATALOG, token, root, authorized)[0] == 404
        metadata_headers = {"Origin": f"http://{metadata}", "Authorization": f"Bearer {token}"}
        assert request(metadata, TREE, token, root, metadata_headers)[0] == 404
        status, _, body = request(workspace, TREE, token, root, authorized)
        assert status == 200
        entries = json.loads(body)["entries"]
        assert len(entries) == 4
        assert {(row["path"], row["kind"], row["ignored"]) for row in entries} == {
            (APPROVED, "file", False), (SECOND, "file", False),
            ("src", "directory", False), ("docs", "directory", False),
        }
        for rel, text in config["files"].items():
            route = f"{PREVIEW}?path={quote(rel, safe='')}"
            status, _, body = request(workspace, route, token, root, authorized)
            assert status == 200
            assert json.loads(body) == {"path": rel, "text": text, "diff": None}
            assert request(workspace, route, token, root, authorized, method="POST")[0] == 405
        omitted = f"{PREVIEW}?path={quote(OMITTED, safe='')}"
        assert request(workspace, omitted, token, root, authorized)[0] == 404
    else:
        assert "--approved-files-server" not in argv and TOKEN_ENV not in os.environ
        # Neither the new Files endpoint nor the old sample API is enabled.
        for route in (TREE, "/api/native-test/workspace-tree"):
            assert request(metadata, route, os.environ[NONCE_ENV], Path(config["root"]),
                           {"Origin": f"http://{metadata}"})[0] == 404

    desktop = os.environ.pop(REAL_DESKTOP)
    os.environ.pop(CONFIG)
    os.execv(desktop, [desktop, *argv])


def is_credential(value):
    return SECRET_SHAPE.fullmatch(value) is not None


def check_config_rejections(desktop, env, check_output, nonce):
    missing_token = {key: value for key, value in env.items() if key != TOKEN_ENV}
    base = [desktop, "--server", "127.0.0.1:1", "--check-native-projects"]
    distinct = [*base, "--approved-files-server", "http://127.0.0.1:2"]
    for args, effective, message in (
        ([*base, "--approved-files-server", "http://127.0.0.1:1"], env,
         "Use separate listeners"),
        (distinct, missing_token, "A local workspace token is required."),
        (distinct, {**env, TOKEN_ENV: nonce}, "Use a separate credential"),
        ([*base, "--approved-files-server", "http://localhost:2"], env,
         "Use an exact numeric http:// loopback origin"),
        ([desktop, "--check-appearance", "--approved-files-server", "http://127.0.0.1:2"],
         env, "--approved-files-server"),
    ):
        rc, out, err = run(args, effective)
        check_output(out + err)
        assert rc != 0 and not out and message in err, "Invalid native Files args were accepted."


def check(server, desktop):
    server, desktop = server.resolve(), desktop.resolve()
    assert (server.parent.name, server.name) == ("debug", "t3-native-server")
    assert (desktop.parent.name, desktop.name) == ("debug", "t3-native-desktop")
    launcher = Path(__file__).resolve().with_name("run_native_projects.sh")
    with tempfile.TemporaryDirectory(prefix="t3-native-project-files-smoke-") as temp:
        area = Path(temp).resolve()
        root = area / "generated workspace"
        scratch = area / "launcher-scratch"
        persistent_state = area / "persistent-catalog"
        wrapper = area / "wrapper-target" / "debug" / desktop.name
        for directory in (root / "src", root / "docs", root / ".git", scratch,
                          persistent_state, wrapper.parent):
            directory.mkdir(mode=0o700, parents=True)
        cfg = area / "wrapper.json"
        wrapper.write_text(
            "#!/bin/sh\nexec " + " ".join(map(shlex.quote, (
                sys.executable, str(Path(__file__).resolve()), "--desktop-probe",
            ))) + ' "$@"\n',
            encoding="utf-8",
        )
        wrapper.chmod(0o700)
        inherited_nonce, inherited_bearer = secrets.token_hex(32), secrets.token_hex(32)
        approved = {name: f"generated-café-{secrets.token_hex(12)}\n" for name in (APPROVED, SECOND)}
        unlisted = {name: f"private-fixture-{secrets.token_hex(12)}\n"
                    for name in (OMITTED, ".git/config.txt")}
        for name, contents in {**approved, **unlisted}.items():
            (root / name).write_text(contents, encoding="utf-8")
        outside = area / "outside.md"
        outside.write_text("generated-outside-file-must-not-be-read\n", encoding="utf-8")
        (root / "src/link.md").symlink_to(outside)
        (root / "src/hard.md").hardlink_to(outside)
        (root / "src/invalid-utf8.rs").write_bytes(b"\xff")
        symlink_root = area / "symlink-project"
        symlink_root.symlink_to(root, target_is_directory=True)
        original_entries = {p.relative_to(root).as_posix() for p in root.rglob("*")}

        env = {
            **clean_env(), "CARGO_TARGET_DIR": str(server.parent.parent),
            "T3_DESKTOP_TARGET_DIR": str(desktop.parent.parent), "TMPDIR": str(scratch),
            NONCE_ENV: inherited_nonce, TOKEN_ENV: inherited_bearer,
            **dict.fromkeys(IGNORED_ENV, "inherited-generated-value-must-not-leak"),
        }
        assert inherited_nonce != inherited_bearer
        executable_env = {
            **env, "T3_DESKTOP_TARGET_DIR": str(wrapper.parent.parent),
            CONFIG: str(cfg), REAL_DESKTOP: str(desktop),
        }

        def check_output(output):
            confidential = [
                str(area), *approved, *unlisted, *[s.strip() for s in approved.values()],
                *[s.strip() for s in unlisted.values()], "generated-outside-file-must-not-be-read",
                "src/hard.md", "src/link.md", "src/invalid-utf8.rs",
            ]
            for value in confidential:
                assert value not in output, "Native projects launcher leaked generated file details."
            assert not SECRET_SHAPE.search(output) and "t3_native_" not in output

        base = ["bash", launcher, "--headless", "--appearance=system", "--no-build"]

        def positive(extra_options, mode, expected, files):
            cfg.write_text(json.dumps({
                "files": files, "root": str(root), "mode": mode,
                "inherited_nonce": inherited_nonce, "inherited_bearer": inherited_bearer,
            }), encoding="utf-8")
            approved_args = ["--approved-files", root, *files] if files else []
            rc, out, err = run([*base, *extra_options, *approved_args], executable_env)
            check_output(out + err)
            assert rc == 0 and not err, "The generated Rust project launcher check failed."
            expected_lines = [BANNER, expected, MARKER] if files else [expected]
            assert out.splitlines() == expected_lines
            assert not list(scratch.iterdir()), "Native project launcher left disposable state."

        # Verify the exact regular and opt-in launcher entry points.
        positive([], "--check-native-projects", CATALOG_OK, {})
        positive([], "--check-native-projects", CATALOG_OK, approved)
        positive(["--synthetic-chat"], "--check-native-project-run", SYNTHETIC_OK, approved)

        # An explicit state directory remains a metadata-only headless check,
        # even when synthetic chat and the separately scoped Files pane are on.
        project_id, thread_id = str(uuid4()), str(uuid4())
        with launch(server, persistent_state, True) as (send_request, nonce, _):
            cookie = login(send_request, nonce, True)
            expect(send_request("POST", DISPATCH, command(
                "project.create", projectId=project_id, title="Persistent generated project",
            ), cookie), 200)
            expect(send_request("POST", DISPATCH, command(
                "thread.create", projectId=project_id, threadId=thread_id,
                title="Persistent generated thread",
            ), cookie), 200)
            expect(send_request("POST", path(thread_id), send("Keep this generated turn"), cookie),
                   200)
            catalog = expect(send_request("GET", CATALOG, headers=cookie), 200)
            turns = expect(send_request("GET", path(thread_id), headers=cookie), 200)
        positive(["--synthetic-chat", "--state-dir", persistent_state],
                 "--check-native-projects", CATALOG_OK, approved)
        with launch(server, persistent_state, True) as (send_request, nonce, _):
            cookie = login(send_request, nonce, True)
            assert expect(send_request("GET", CATALOG, headers=cookie), 200) == catalog
            assert expect(send_request("GET", path(thread_id), headers=cookie), 200) == turns

        for files in (
            [root], ["relative-project", APPROVED], [root, APPROVED, APPROVED],
            [root, "../outside.md"], [root, root / OMITTED], [root, ".git/config.txt"],
            [root, "src/link.md"], [root, "src/hard.md"], [root, "src/invalid-utf8.rs"],
            [root, "src/missing.md"], [symlink_root, APPROVED], [root, APPROVED, "--headless"],
            [root, *(f"src/generated-{i}.md" for i in range(33))],
        ):
            rc, out, err = run([*base, "--approved-files", *files], env)
            check_output(out + err)
            assert rc != 0 and MARKER not in out, "An invalid Files approval launched successfully."
            assert not list(scratch.iterdir()), "Rejected approval left disposable state."

        check_config_rejections(desktop, env, check_output, inherited_nonce)
        assert {p.relative_to(root).as_posix() for p in root.rglob("*")} == original_entries
        for name, contents in {**approved, **unlisted}.items():
            assert (root / name).read_text(encoding="utf-8") == contents
        assert outside.read_text(encoding="utf-8") == "generated-outside-file-must-not-be-read\n"


if __name__ == "__main__":
    if sys.argv[1:2] == ["--desktop-probe"]:
        try:
            probe_desktop(sys.argv[2:])
        except Exception:
            sys.exit("Native project Files smoke wrapper rejected unexpected launcher wiring.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("desktop", type=Path)
    args = parser.parse_args()
    check(args.server, args.desktop)
    print("Native project launcher validated approved Files, separate origins, and no sample fallback.")
