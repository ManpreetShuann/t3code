"""Exercise explicit, one-shot permission choices on the generated ACP peer."""

import argparse
from pathlib import Path
import tempfile
import time
from uuid import UUID, uuid4

from smoke_native_project_chat import CATALOG, DISPATCH, command, expect, launch, login, path, send

LABEL = "Show a generated preview message"
EMPTY = {"turns": [], "before": None}
ACTIVE = {"running", "stopping", "committing"}
TERMINAL = {"completed", "stopped", "failed"}


def routes(thread, command_id):
    start = f"{CATALOG}/threads/{thread}/runs?permission=fixture"
    status = f"{CATALOG}/threads/{thread}/runs/{command_id}"
    return start, status, f"{status}/permission", f"{status}/stop"


def check_snapshot(result):
    body = expect(result, 200)
    fields = set(body) - {"permission"}
    assert fields == {"phase", "text", "turn"}, "Unexpected permission run fields."
    assert body["phase"] in ACTIVE | TERMINAL and isinstance(body["text"], str)
    if "permission" in body:
        prompt = body["permission"]
        assert body["phase"] == "running" and body["turn"] is None
        assert set(prompt) == {"challenge", "label"} and prompt["label"] == LABEL
        challenge = UUID(prompt["challenge"])
        assert challenge.version == 4 and str(challenge) == prompt["challenge"]
    if body["phase"] != "completed":
        assert body["turn"] is None
    return body


def poll(request, status, cookie, required):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        value = check_snapshot(request("GET", status, headers=cookie))
        if required(value):
            return value
        assert value["phase"] not in TERMINAL, (
            f"Synthetic permission run reached {value['phase']} before the required state."
        )
        time.sleep(0.025)
    raise AssertionError("Synthetic permission state was not observed.")


def wait_for_prompt(request, status, cookie):
    body = poll(request, status, cookie, lambda value: "permission" in value)
    assert "Generated preview message." not in body["text"], (
        "The generated action ran before an Allow once choice."
    )
    return body["permission"]["challenge"]


def choice(challenge, decision):
    return {"challenge": challenge, "decision": decision}


def smoke(binary):
    project, allowed, denied, stopped, expired, other = (str(uuid4()) for _ in range(6))
    payloads = {
        allowed: send("Generated allow-once case"),
        denied: {**send("Generated deny case"), "model": "baseline"},
        stopped: send("Generated Stop case"),
        expired: send("Generated vanished client case"),
    }
    expected_commits = {}
    recorded_challenges = {}

    with tempfile.TemporaryDirectory(prefix="t3-project-permission-smoke-") as scratch:
        state = Path(scratch).resolve() / "catalog"
        state.mkdir(mode=0o700)
        with launch(binary, state, False) as (request, nonce, _):
            cookie = login(request, nonce, False)
            expect(request("POST", DISPATCH, command(
                "project.create", projectId=project, title="Generated ACP permission project",
            ), cookie), 200)
            for thread in (allowed, denied, stopped, expired, other):
                expect(request("POST", DISPATCH, command(
                    "thread.create", projectId=project, threadId=thread,
                    title="Generated ACP permission thread",
                ), cookie), 200)
            example = payloads[allowed]
            start, _, decide, _ = routes(allowed, example["commandId"])
            expect(request("POST", start, example, cookie), 404)
            expect(request("POST", decide, choice(str(uuid4()), "allow_once"), cookie), 404)

        with launch(binary, state, True) as (request, nonce, _):
            cookie = login(request, nonce, True)
            example = payloads[allowed]
            start, _, decide, _ = routes(allowed, example["commandId"])
            arbitrary = choice(str(uuid4()), "allow_once")
            expect(request("POST", start, example), 401)
            expect(request("POST", decide, arbitrary), 401)
            for wrong in ({"Origin": None}, {"Origin": "http://other.invalid"},
                          {"Host": "other.invalid"}):
                headers = {**cookie, **wrong}
                expect(request("POST", start, example, headers), 403)
                expect(request("POST", decide, arbitrary, headers), 403)
            for suffix in ("?permission=always", "?permission=fixture&extra=1"):
                expect(request("POST", start.split("?")[0] + suffix, example, cookie), 400)
            expect(request("POST", start, {**example, "profile": "legacy-load"}, cookie), 400)
            expect(request("POST", decide, arbitrary, cookie), 404)
            expect(request("POST", f"{path(allowed)}?permission=fixture", example, cookie), 400)

            # Permission-looking text must not opt an ordinary run into the fixture.
            ordinary = send("Show a generated preview message")
            start, status, decide, _ = routes(other, ordinary["commandId"])
            initial = check_snapshot(request("POST", start.split("?")[0], ordinary, cookie))
            assert "permission" not in initial

            def ordinary_completed(value):
                assert "permission" not in value, "Ordinary run synthesized a permission request."
                return value["phase"] == "completed"

            completed = poll(request, status, cookie, ordinary_completed)
            assert completed["text"] == "ACP fixture: Show a generated preview message"
            expected_commits[other] = {"turns": [completed["turn"]], "before": None}

            challenges = set()
            for thread, action, reply in (
                (allowed, "allow_once", "ACP fixture: Generated preview message."),
                (denied, "deny", "ACP fixture: [Baseline] Permission denied."),
            ):
                payload = payloads[thread]
                start, status, decide, _ = routes(thread, payload["commandId"])
                initial = check_snapshot(request("POST", start, payload, cookie))
                assert initial["phase"] == "running"
                challenge = wait_for_prompt(request, status, cookie)
                assert challenge not in challenges, "Separate runs produced a reused challenge."
                for prior in (*challenges, str(uuid4())):
                    expect(request("POST", decide, choice(prior, "allow_once"), cookie), 409)
                challenges.add(challenge)
                recorded_challenges[thread] = challenge
                _, _, wrong_thread, _ = routes(other, payload["commandId"])
                expect(request("POST", wrong_thread, choice(challenge, "allow_once"), cookie), 404)
                expect(request("POST", decide, choice(challenge, "allow_always"), cookie), 400)
                expect(request("POST", decide, {**choice(challenge, action), "extra": True},
                               cookie), 400)
                assert expect(request("GET", path(thread), headers=cookie), 200) == EMPTY
                expect(request("POST", start.split("?")[0], payload, cookie), 409)
                assert wait_for_prompt(request, status, cookie) == challenge
                repeated = check_snapshot(request("POST", start, payload, cookie))
                assert repeated["permission"]["challenge"] == challenge

                accepted = check_snapshot(request("POST", decide, choice(challenge, action), cookie))
                assert "permission" not in accepted
                expect(request("POST", decide, choice(challenge, action), cookie), 409)
                expect(request("POST", decide, choice(challenge, "deny" if action == "allow_once"
                                                      else "allow_once"), cookie), 409)
                completed = poll(request, status, cookie, lambda value: value["phase"] == "completed")
                assert completed["text"] == reply and "permission" not in completed
                turn = completed["turn"]
                assert turn["ordinal"] == 1 and turn["commandId"] == payload["commandId"]
                assert turn["text"] == payload["text"] and turn["reply"] == reply
                assert "permission" not in turn and challenge not in str(turn)
                expected_commits[thread] = {"turns": [turn], "before": None}
                assert expect(request("GET", path(thread), headers=cookie), 200) == (
                    expected_commits[thread]
                )
                expect(request("POST", decide, choice(challenge, action), cookie), 409)

            payload = payloads[stopped]
            start, status, decide, stop = routes(stopped, payload["commandId"])
            check_snapshot(request("POST", start, payload, cookie))
            challenge = wait_for_prompt(request, status, cookie)
            recorded_challenges[stopped] = challenge
            stopping = check_snapshot(request("POST", stop, headers=cookie))
            assert stopping["phase"] in {"stopping", "stopped"} and "permission" not in stopping
            expect(request("POST", decide, choice(challenge, "allow_once"), cookie), 409)
            terminal = poll(request, status, cookie, lambda value: value["phase"] == "stopped")
            assert terminal == {"phase": "stopped", "text": "", "turn": None}
            assert expect(request("GET", path(stopped), headers=cookie), 200) == EMPTY

            payload = payloads[expired]
            start, status, decide, _ = routes(expired, payload["commandId"])
            check_snapshot(request("POST", start, payload, cookie))
            challenge = wait_for_prompt(request, status, cookie)
            recorded_challenges[expired] = challenge
            # Deliberately stop polling past the three-second renewable lease.
            # No observer/consumer is available to approve the synthetic request.
            time.sleep(3.25)
            expect(request("POST", decide, choice(challenge, "allow_once"), cookie), 409)
            terminal = poll(request, status, cookie, lambda value: value["phase"] == "failed")
            assert terminal == {"phase": "failed", "text": "", "turn": None}
            assert expect(request("GET", path(expired), headers=cookie), 200) == EMPTY

        with launch(binary, state, True) as (request, nonce, _):
            cookie = login(request, nonce, True)
            for thread in (allowed, denied, stopped, expired, other):
                assert expect(request("GET", path(thread), headers=cookie), 200) == (
                    expected_commits.get(thread, EMPTY)
                )
            for thread in (allowed, denied):
                payload = payloads[thread]
                start, status, decide, _ = routes(thread, payload["commandId"])
                completed = check_snapshot(request("GET", status, headers=cookie))
                assert completed["phase"] == "completed" and "permission" not in completed
                assert completed["turn"] == expected_commits[thread]["turns"][0]
                expect(request("POST", start, payload, cookie), 409)
                expect(request("POST", decide, choice(recorded_challenges[thread], "allow_once"),
                               cookie), 404)
            payload = payloads[expired]
            _, status, decide, _ = routes(expired, payload["commandId"])
            expect(request("GET", status, headers=cookie), 404)
            expect(request("POST", decide, choice(recorded_challenges[expired], "allow_once"),
                           cookie), 404)

            # Stop persists only a terminal receipt, never its approval challenge.
            payload = payloads[stopped]
            start, status, decide, stop = routes(stopped, payload["commandId"])
            stopped_receipt = {"phase": "stopped", "text": "", "turn": None}
            assert check_snapshot(request("GET", status, headers=cookie)) == stopped_receipt
            assert check_snapshot(request("POST", start, payload, cookie)) == stopped_receipt
            assert check_snapshot(request("POST", stop, headers=cookie)) == stopped_receipt
            expect(request("POST", start.split("?")[0], payload, cookie), 409)
            expect(request("POST", decide, choice(recorded_challenges[stopped], "allow_once"),
                           cookie), 404)
            assert expect(request("GET", path(stopped), headers=cookie), 200) == EMPTY

            # A fresh command on the same thread can ask again, but an old
            # challenge never approves the new run.
            fresh = send(payload["text"])
            start, status, decide, stop = routes(stopped, fresh["commandId"])
            check_snapshot(request("POST", start, fresh, cookie))
            challenge = wait_for_prompt(request, status, cookie)
            assert challenge not in recorded_challenges.values()
            expect(request("POST", decide, choice(recorded_challenges[stopped], "allow_once"),
                           cookie), 409)
            assert wait_for_prompt(request, status, cookie) == challenge
            check_snapshot(request("POST", stop, headers=cookie))
            assert poll(request, status, cookie, lambda value: value["phase"] == "stopped") == (
                stopped_receipt
            )
            assert expect(request("GET", path(stopped), headers=cookie), 200) == EMPTY


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    args = parser.parse_args()
    smoke(args.server.resolve())
    print("Synthetic ACP permission verified: allow once, denial, Stop, lease and restart.")
