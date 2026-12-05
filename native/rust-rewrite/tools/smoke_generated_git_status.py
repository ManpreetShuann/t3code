"""Check that the public Git probe reads real status without user state."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def main(server):
    with tempfile.TemporaryDirectory(prefix="t3-git-probe-smoke-") as scratch:
        temp = Path(scratch).resolve()
        env = {"TMPDIR": str(temp)}
        # Generated Git has no workspace path or state argument.
        run = subprocess.run(
            [str(server), "--probe-generated-git-status"],
            cwd=temp, env=env, capture_output=True, text=True, check=True, timeout=10,
        )
        assert not run.stderr
        assert str(temp) not in run.stdout
        result = json.loads(run.stdout)
        assert set(result) == {"branch", "entries"} and result["branch"] == "main"
        assert {
            record["path"]: (record["kind"], record["index"], record["worktree"])
            for record in result["entries"]
        } == {
            "staged.txt": ("tracked", "A", None),
            "unstaged.txt": ("tracked", None, "M"),
            "untracked notes.txt": ("untracked", None, None),
        }
        assert len(result["entries"]) == 3
        assert not list(temp.iterdir()), "The generated repository was not cleaned up."
        diff_run = subprocess.run(
            [str(server), "--probe-generated-git-diff"],
            cwd=temp, env=env, capture_output=True, text=True, check=True, timeout=10,
        )
        assert not diff_run.stderr and str(temp) not in diff_run.stdout
        diff = json.loads(diff_run.stdout)
        assert set(diff) == {"staged", "unstaged"}
        for scope, path, inserted, deleted in (
            ("staged", "staged.txt", 1, 0), ("unstaged", "unstaged.txt", 1, 1),
        ):
            part = diff[scope]
            assert set(part) == {"path", "patch", "insertions", "deletions"}
            assert part["path"] == path and (part["insertions"], part["deletions"]) == (
                inserted, deleted
            )
            assert part["patch"].startswith(f"diff --git a/{path} b/{path}\n")
            assert "\n@@ " in part["patch"] and "untracked notes" not in part["patch"]
        assert not list(temp.iterdir()), "The generated Git diff left a repository."
        refused = subprocess.run(
            [str(server), "--probe-generated-git-status", "--state-dir", str(temp / "unused")],
            cwd=temp, env=env, capture_output=True, timeout=5, check=False,
        )
        assert refused.returncode != 0 and not list(temp.iterdir())
    print("Generated Git status and staged/unstaged patch reads verified.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
