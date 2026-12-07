"""Read disabled ACP draft metadata after replacement and deletion survive restart.

Only newly generated local drafts are used. Neither command exists or is run,
and the reopened listener receives no mutation except session bootstrap.
"""

import argparse
from pathlib import Path
import secrets
import tempfile

from smoke_native_project_acp_drafts import (
    AUTH, COMMAND, DRAFTS, REMOVE, checked_revision, draft_edit, launch, sign_in,
)
from smoke_native_project_chat import expect


def smoke(server, root):
    state = root / "provider-readiness"
    state.mkdir(mode=0o700)
    retain = "readiness_keep"
    remove = "readiness_remove"
    label = "Disabled readiness draft café"
    paths = [root / f"never-execute-{index}" for index in range(3)]
    args = [f"private-fixture-argument-{secrets.token_hex(12)}" for _ in paths]
    confined = (str(root), *(path.name for path in paths), *args)

    def draft(instance_id, display_name, index):
        return {
            "selection": {
                "source": "local",
                "commandPath": str(paths[index]),
                "commandArgs": [args[index]],
            },
            "instanceIdOverride": instance_id,
            "label": display_name,
        }

    def row(instance_id, display_name, revision):
        return {
            "instanceId": instance_id,
            "displayName": display_name,
            "enabled": False,
            "source": "local",
            "revision": revision,
        }

    with launch(server, state, enabled=True, confined=confined) as (request, nonce, _):
        old_cookie = sign_in(request, nonce, enabled=True)

        def listed():
            body = expect(request("GET", DRAFTS, headers=old_cookie), 200)
            assert set(body) == {"drafts"}
            rows = {item["instanceId"]: item for item in body["drafts"]}
            assert len(rows) == len(body["drafts"]), "Fixture returned duplicate draft IDs."
            return rows

        assert listed() == {}
        removed_label = "Disabled draft to remove"
        for payload in (draft(retain, label, 0), draft(remove, removed_label, 1)):
            assert expect(request("POST", DRAFTS, payload, old_cookie), 201) == {
                "instanceId": payload["instanceIdOverride"], "enabled": False,
            }
        initial = listed()
        previous = checked_revision(initial[retain])
        discarded = checked_revision(initial[remove])
        assert initial == {
            retain: row(retain, label, previous),
            remove: row(remove, removed_label, discarded),
        }

        assert expect(request("POST", COMMAND, draft_edit(
            retain, previous, commandPath=str(paths[2]), commandArgs=[args[2]],
        ), old_cookie), 204) is None
        replaced = listed()
        current = checked_revision(replaced[retain])
        assert current != previous
        durable = row(retain, label, current)
        assert replaced == {retain: durable, remove: initial[remove]}

        assert expect(request("POST", REMOVE, draft_edit(remove, discarded), old_cookie), 204) is None
        assert listed() == {retain: durable}

    with launch(server, state, enabled=True, confined=confined) as (request, nonce, _):
        def read_only(method, route, body=None, headers=None):
            assert (method, route) in {("POST", AUTH), ("GET", DRAFTS)}, (
                "The reopened fixture must not receive writes beyond its browser session bootstrap."
            )
            return request(method, route, body, headers)

        expect(read_only("GET", DRAFTS, headers=old_cookie), 401)
        cookie = sign_in(read_only, nonce, enabled=True)
        assert cookie != old_cookie
        expect(read_only("GET", DRAFTS, headers=old_cookie), 401)
        for _ in range(2):
            assert expect(read_only("GET", DRAFTS, headers=cookie), 200) == {"drafts": [durable]}

    assert not any(path.exists() for path in paths)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Built t3-native-server executable.")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="t3-provider-readiness-") as temp:
        smoke(args.server.resolve(), Path(temp).resolve())
    print("Reopened disabled ACP draft metadata without leaking command details or restoring deleted drafts.")
