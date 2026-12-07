"""Verify duplicate-named sibling threads keep distinct UUIDs across reopen."""

import argparse
from pathlib import Path
import tempfile
from uuid import uuid4

from smoke_native_projects import CATALOG, DISPATCH, LOGIN, command, expect, server, sign_in


def smoke(binary, root):
    state = root / "catalog"
    state.mkdir(mode=0o700)
    project, first, second = (str(uuid4()) for _ in range(3))
    title = "Same synthetic thread title café"
    renamed = "Rename only first synthetic thread"

    def thread(identifier, display=title, archived=None):
        return {
            "id": identifier, "projectId": project, "title": display, "archivedSequence": archived,
        }

    def verify(snapshot, sequence, first_row, second_row):
        assert set(snapshot) == {"sequence", "projects", "threads"}
        assert snapshot["sequence"] == sequence
        assert snapshot["projects"] == [{"id": project, "title": "Synthetic identity project"}]
        assert len(snapshot["threads"]) == 2
        assert {row["id"]: row for row in snapshot["threads"]} == {
            first: first_row, second: second_row,
        }

    with server(binary, root, state, True) as (request, nonce, _):
        old_cookie = sign_in(request, nonce, True)
        changes = [
            command("project.create", projectId=project, title="Synthetic identity project"),
            command("thread.create", projectId=project, threadId=first, title=title),
            command("thread.create", projectId=project, threadId=second, title=title),
            command("thread.metadata.update", threadId=first, title=renamed),
            command("thread.archive", threadId=second),
        ]
        for sequence, change in enumerate(changes, 1):
            assert expect(request("POST", DISPATCH, change, old_cookie), 200) == {
                "sequence": sequence,
            }
            if sequence == 3:
                verify(expect(request("GET", headers=old_cookie), 200), 3,
                       thread(first), thread(second))
            elif sequence == 4:
                verify(expect(request("GET", headers=old_cookie), 200), 4,
                       thread(first, renamed), thread(second))

    with server(binary, root, state, True) as (request, nonce, _):
        def read_only(method, route=CATALOG, body=None, headers=None):
            assert (method, route) in {("POST", LOGIN), ("GET", CATALOG)}
            return request(method, route, body, headers)

        expect(read_only("GET", headers=old_cookie), 401)
        cookie = sign_in(read_only, nonce, True)
        snapshot = expect(read_only("GET", headers=cookie), 200)
        verify(snapshot, 5, thread(first, renamed), thread(second, archived=5))
        assert expect(read_only("GET", headers=cookie), 200) == snapshot


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-native-thread-identity-") as scratch:
        smoke(args.server.resolve(), Path(scratch).resolve())
    print("Duplicate-named threads retained distinct UUIDs through rename, archive, and reopen.")
