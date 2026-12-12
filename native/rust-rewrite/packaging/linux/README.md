# Native Workbench for Linux

This private, unsigned preview bundles the GPUI desktop and Rust server. Run it
on a compatible Linux system with Bash, GNU coreutils, a graphical session, a
Vulkan driver, XCB and xkbcommon including xkbcommon-x11. Install Git for
source control. The launcher needs neither Cargo nor Electron.

## Build from the Rust rewrite directory

```sh
packaging/linux/bundle
```

The last output line gives the archive path under `target/bundles`. The script
builds both locked Cargo projects in release mode. To package local builds
without compiling, pass `--existing-release` or `--existing-debug`. Use
`python3 packaging/linux/smoke.py ARCHIVE` to check a trusted build with
temporary home, workspace and state directories.

## Install or run directly

Extract your trusted archive into an empty directory and enter its single
subdirectory. The checksums detect corruption and do not authenticate releases.

```sh
./launch --check
./install
"$HOME/.local/bin/native-workbench" "$PWD" --port 43831
```

The installer also adds a Native Workbench application menu entry on standard
home paths. Replace `"$PWD"` with a project directory you trust. Use `./launch` instead of
installing to run from the extracted folder. Omitting the workspace opens a
dedicated workspace under `$XDG_DATA_HOME/native-workbench`. The desktop
starts, pairs with and owns its bundled server on IPv4 loopback. Close the app
before reopening the same state. Keep the same port on subsequent launches to
reuse the pairing. The first run does not import Electron data.

The server keeps state in `$XDG_DATA_HOME/native-workbench/server-state` and
the desktop keeps pairing credentials in `$XDG_CONFIG_HOME/native-workbench`.
The default roots are `~/.local/share` and `~/.config`. Keep these private
directories outside project workspaces.

## Upgrade and remove

Run the new archive's installer to switch the launcher. Versions stay under
`~/.local/lib/native-workbench`. Running an older version's `install` restores
its binaries only. Back up state before changing versions. Remove the installed
launcher symlink, `$XDG_DATA_HOME/applications/native-workbench.desktop`
and version directories to uninstall without deleting user data.

## Optional history import

Quit both servers first. Read `tools/IMPORT_STATE.md` for compatibility and
rollback limits. Use a fresh profile so the existing native installation
keeps its own pairing and history. Import requires Python with recent SQLite.

```sh
app="$HOME/.local/bin/native-workbench"
"$app" --profile imported --import-history "$HOME/.t3/userdata" --assets --dry-run
"$app" --profile imported --import-history "$HOME/.t3/userdata" --assets --apply
"$app" --profile imported "$PWD" --port 43832
```

Check the dry-run counts before applying. The copy goes under
`native-workbench/profiles/imported/server-state` in the data directory.
Launching without the profile selects the default installation again.
Both profiles may still edit the same project files.
