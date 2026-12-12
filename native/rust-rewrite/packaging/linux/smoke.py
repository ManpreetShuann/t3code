"""Exercise a trusted Linux bundle without a display or a provider."""

import http.client
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import subprocess
import sys
import tempfile
import time


def check_server(server, workspace, env, state=None):
    command = [
        server, "--listen", "127.0.0.1:0",
        "--state-dir", state or workspace.parent / "state", "--workspace-services", workspace,
    ]
    with subprocess.Popen(command, cwd=workspace, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL) as child:
        try:
            output = b""
            deadline = time.monotonic() + 20
            with selectors.DefaultSelector() as selector:
                selector.register(child.stdout, selectors.EVENT_READ)
                while selector.select(max(0, deadline - time.monotonic())):
                    chunk = os.read(child.stdout.fileno(), 8192)
                    if not chunk or len(output) > 65536:
                        break
                    output += chunk
                    match = re.search(rb"Listening on http://127\.0\.0\.1:(\d+)\s", output)
                    if match and b"/pair#token=" in output:
                        connection = http.client.HTTPConnection("127.0.0.1", int(match[1]), timeout=5)
                        try:
                            connection.request("GET", "/.well-known/t3/environment")
                            response = connection.getresponse()
                            descriptor = json.load(response)
                            if response.status == 200 and descriptor["orchestrationProtocolVersion"] == 2:
                                return
                        finally:
                            connection.close()
                        break
            raise RuntimeError("Bundled server did not announce pairing and protocol v2")
        finally:
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()


def main(archive):
    with tempfile.TemporaryDirectory(prefix="native smoke ") as temp:
        root = Path(temp)
        env = {"HOME": temp, "PATH": os.environ["PATH"]}
        subprocess.run(["tar", "-xzf", archive, "-C", temp], check=True, env=env)
        (bundle,) = root.iterdir()
        launcher = root / ".local/bin/native-workbench"
        for _ in range(2):
            subprocess.run([bundle / "install"], check=True, env=env, stdout=subprocess.DEVNULL)
        subprocess.run([launcher, "--check"], check=True, env=env)
        entry = root / ".local/share/applications/native-workbench.desktop"
        if f'Exec="{launcher}"' not in entry.read_text():
            raise RuntimeError("Application menu does not point at the installed launcher")
        if shutil.which("desktop-file-validate"):
            subprocess.run(["desktop-file-validate", entry], check=True, env=env)
        workspace = root / "test workspace"
        workspace.mkdir()
        installed = launcher.resolve().parent
        check_server(installed / "bin/t3-native-server", workspace, env)
        # Capture the launcher's exact argv without opening a graphical window.
        desktop = installed / "bin/t3-native-desktop"
        desktop.write_text('#!/bin/bash\nprintf "%s\\0" "$@"\n')
        args = subprocess.check_output([launcher, workspace, "--port", "43989"], env=env)
        expected = [
            "--app", "--server", "127.0.0.1:43989", "--spawn-server",
            str(installed / "bin/t3-native-server"), "--state-dir",
            str(root / ".local/share/native-workbench/server-state"),
            "--workspace-dir", str(workspace), "",
        ]
        if args.decode().split("\0") != expected:
            raise RuntimeError("Unexpected desktop launcher arguments")
        profile = [launcher, "--profile", "imported"]
        source = root / "old state"
        source.mkdir()
        import sqlite3
        schema = installed / "server/src/services/orchestration"
        with sqlite3.connect(source / "statev2.sqlite") as db:
            db.executescript((schema / "schema.sql").read_text().replace("\n--;", ";"))
            db.executemany("INSERT INTO effect_sql_migrations(migration_id,name) VALUES (?,?)",
                           [line.split("\t", 1) for line in (schema / "migrations.tsv").read_text().splitlines() if line])
        db.close()
        copy = root / ".local/share/native-workbench/profiles/imported/server-state"
        command = [*profile, "--import-history", source]
        subprocess.run(command, check=True, env=env)
        assert not copy.exists()
        subprocess.run([*command, "--apply"], check=True, env=env)
        assert (copy / "statev2.sqlite").is_file()
        check_server(installed / "bin/t3-native-server", workspace, env, copy)
        assert subprocess.run([*command, "--apply"], capture_output=True, env=env).returncode != 0
        args = subprocess.check_output([*profile, workspace, "--port", "43989"], env=env)
        expected[expected.index("--state-dir") + 1] = str(copy)
        assert args.decode().split("\0") == expected
        for invalid in [["--profile", "../bad"], [root], [workspace, "--port", "65536"], [root / "missing"]]:
            if subprocess.run([launcher, *invalid], env=env, capture_output=True).returncode != 2:
                raise RuntimeError("Launcher did not reject invalid workspace or port")
        if subprocess.run([launcher, "--check"], env=env, capture_output=True).returncode == 0:
            raise RuntimeError("Checksum validation missed the replaced desktop binary")
        print("Install, reinstall, loopback server, launcher and checksum checks passed.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
