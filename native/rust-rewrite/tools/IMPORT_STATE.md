# Copy settled T3 history to the Rust server

Use Python 3.10+ with a recent SQLite build that supports FTS5, trigram search
and contentless deletes. The importer uses the schema and migration ledger
from this checkout. It refuses mismatched ledgers and never upgrades the
original database.

1. Finish active turns and clear queued messages. Quit the original desktop
   and stop its server cleanly. Keep both stopped throughout the copy.
   If SQLite sidecars remain, let the original server close the database
   cleanly. Never remove the sidecars by hand.
2. From `native/rust-rewrite`, choose an **existing private parent** and a
   **new destination name** outside the original state directory. The source
   must be a trusted local directory containing `statev2.sqlite`.

   ```sh
   src="$HOME/.t3/userdata"
   dst="$HOME/t3-rust-import"
   python3 tools/import_state.py "$src" "$dst" --dry-run --assets
   python3 tools/import_state.py "$src" "$dst" --apply --assets
   ```

   Without `--apply` the tool checks compatibility and prints counts without
   creating the destination. Both commands should report the same project,
   thread and message counts. `--assets` includes attachments and themes.
   Add `--settings` to both commands to include settings and keybindings.
   Review settings first because they may contain private data and executable
   commands. File links are rejected.

3. Point the Rust server's `--state-dir` at **the copy only**. For example,
   with a built binary and a trusted workspace, use
   `target/debug/t3-native-server --state-dir "$dst" --workspace-services "$PWD"`.
   Pair again and check projects, threads, history and search before writing.
   Existing project and worktree paths still refer to their original files.
   Using the copied state does not isolate workspace edits.
4. To roll back, quit Rust and restart the original installation with its
   original state. Keep the copy private. Changes made to the copy do not
   sync back, and rollback does not undo changes to workspace files.

The import rebuilds history and search in a fresh database. It skips pending
and running outbox effects, authentication grants, secrets, scheduled jobs,
workflow execution state, runtime caches and server identity. It does not
resume running agents or copy worktrees. Chat history may itself contain
sensitive material.

Run `python3 -B tools/test_import_state.py` to exercise the importer on synthetic
databases without reading a user profile.
