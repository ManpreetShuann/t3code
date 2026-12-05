"""Verify native project appearance persistence without a graphical session."""

import argparse
from pathlib import Path
import tempfile
from uuid import uuid4

from smoke_approved_files_chat import SECRET_SHAPE, run
from smoke_local_workspace import clean_env
from smoke_native_projects import CATALOG, DISPATCH, command, expect, server, sign_in

APPEARANCE = f"{CATALOG}/appearance"


def setting(request, cookie, expected):
    assert expect(request("GET", APPEARANCE, headers=cookie), 200) == {"appearance": expected}


def update(request, cookie, mode):
    response = request("PUT", APPEARANCE, {"appearance": mode}, cookie)
    assert expect(response, 204) is None


def probe(binary, desktop, root, state, expected, flags=()):
    with server(binary, root, state, True) as (_, nonce, address):
        rc, out, err = run([
            desktop, "--server", address, "--check-native-projects",
            "--check-native-project-appearance", *flags,
        ], {**clean_env(), "T3_NATIVE_DESKTOP_BOOTSTRAP": nonce, "TMPDIR": str(root)})
        assert rc == 0 and not err and out.splitlines() == [f"Native project appearance: {expected}"]
        assert str(root) not in out and not SECRET_SHAPE.search(out)


def smoke(binary, desktop, root):
    state = root / "generated-catalog"
    inactive = root / "disabled-fixture"
    default_state = root / "fresh-generated-catalog"
    for directory in (state, inactive, default_state):
        directory.mkdir(mode=0o700)

    with server(binary, root, inactive, False) as (request, nonce, _):
        cookie = sign_in(request, nonce, False)
        expect(request("GET", APPEARANCE, headers=cookie), 404)
        expect(request("PUT", APPEARANCE, {"appearance": "light"}, cookie), 404)

    with server(binary, root, state, True) as (request, nonce, address):
        expect(request("GET", APPEARANCE), 401)
        expect(request("PUT", APPEARANCE, {"appearance": "light"}), 401)
        cookie = sign_in(request, nonce, True)
        for not_same_origin in (
            {"Origin": None}, {"Origin": f"http://{address}/"},
            {"Origin": "http://elsewhere.invalid"}, {"Host": "elsewhere.invalid"},
        ):
            headers = {**cookie, **not_same_origin}
            expect(request("GET", APPEARANCE, headers=headers), 403)
            expect(request("PUT", APPEARANCE, {"appearance": "light"}, headers), 403)
        reject = {**cookie, "Cookie": "invalid=test"}
        expect(request("GET", APPEARANCE, headers=reject), 401)
        expect(request("PUT", APPEARANCE, {"appearance": "light"}, reject), 401)
        queried = f"{APPEARANCE}?appearance=light"
        expect(request("GET", queried, headers=cookie), 400)
        expect(request("PUT", queried, {"appearance": "light"}, cookie), 400)
        assert expect(request("HEAD", APPEARANCE, headers=cookie), 405) is None
        expect(request("POST", APPEARANCE, {"appearance": "system"}, cookie), 405)
        setting(request, cookie, None)

        project, thread = str(uuid4()), str(uuid4())
        expect(request("POST", DISPATCH, command(
            "project.create", projectId=project, title="Generated appearance project",
        ), cookie), 200)
        expect(request("POST", DISPATCH, command(
            "thread.create", projectId=project, threadId=thread, title="Generated thread",
        ), cookie), 200)
        snapshot = expect(request("GET", CATALOG, headers=cookie), 200)
        assert snapshot["sequence"] == 2

        for invalid_body in (
            b"null", b'{"appearance":',
            b'{"appearance":"dark","appearance":"light"}',
            {}, {"appearance": None}, {"appearance": True}, {"appearance": "Dark"},
            {"appearance": " SYSTEM "}, {"appearance": "automatic"},
            {"appearance": "dark", "path": "generated/unrelated"},
        ):
            expect(request("PUT", APPEARANCE, invalid_body, cookie), 400)
        expect(request("PUT", APPEARANCE, {"appearance": "x" * 130}, cookie), 413)
        setting(request, cookie, None)
        for mode in ("dark", "light", "system"):
            update(request, cookie, mode)
            setting(request, cookie, mode)
            assert expect(request("GET", CATALOG, headers=cookie), 200) == snapshot
        expect(request("PUT", APPEARANCE, {"appearance": None}, cookie), 400)
        setting(request, cookie, "system")

    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        setting(request, cookie, "system")
        assert expect(request("GET", CATALOG, headers=cookie), 200) == snapshot
        update(request, cookie, "light")

    if desktop is not None:
        probe(binary, desktop, root, default_state, "dark")
        probe(binary, desktop, root, default_state, "system", ("--appearance=system",))
        probe(binary, desktop, root, state, "light")
        probe(binary, desktop, root, state, "dark", ("--appearance", "dark"))
        probe(binary, desktop, root, state, "system", ("--appearance=system",))
        probe(binary, desktop, root, state, "light")
        with server(binary, root, default_state, True) as (request, nonce, _):
            cookie = sign_in(request, nonce, True)
            setting(request, cookie, None)

    with server(binary, root, state, True) as (request, nonce, _):
        cookie = sign_in(request, nonce, True)
        setting(request, cookie, "light")
        assert expect(request("GET", CATALOG, headers=cookie), 200) == snapshot


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--desktop", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-project-appearance-smoke-") as temp:
        smoke(args.server.resolve(), args.desktop.resolve() if args.desktop else None,
              Path(temp).resolve())
    print("Native project appearance settings verified on generated state and after restart.")
