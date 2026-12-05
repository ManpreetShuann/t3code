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
        refused = subprocess.run(
            [str(server), "--probe-generated-git-status", "--state-dir", str(temp / "unused")],
            cwd=temp, env=env, capture_output=True, timeout=5, check=False,
        )
        assert refused.returncode != 0 and not list(temp.iterdir())
    print("Generated Git status verified staged, unstaged and untracked files.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
