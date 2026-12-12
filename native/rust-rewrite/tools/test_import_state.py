import sqlite3
import stat
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

import import_state as importer


class TestStateImport(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.source = Path(root.name) / "original userdata"
        self.source.mkdir()
        self.db = self.source / importer.DATABASE
        self.destination = Path(root.name) / "new"
        with closing(sqlite3.connect(self.db)) as db:
            importer.create_schema(db)
            db.executemany(
                "INSERT INTO effect_sql_migrations(migration_id,name) VALUES (?,?)",
                importer.manifest(),
            )
            db.executescript("""
                INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
                    VALUES ('p','Sample','/example','[]','now','now');
                INSERT INTO orchestration_v2_projection_threads(
                    thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                    created_at,updated_at,payload_json)
                    VALUES ('t','p','Sample','test','sandbox','chat','now','now','{}');
                INSERT INTO orchestration_v2_projection_messages(
                    message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
                    VALUES ('m','t','user',0,'now','now','{"text":"sample question"}');
                INSERT INTO auth_pairing_links(id,credential,method,scopes,subject,created_at,expires_at)
                    VALUES ('pair','synthetic','none','[]','local','now','later');
                INSERT INTO orchestration_v2_effect_outbox(
                    effect_id,command_id,thread_id,effect_type,payload_json,status,available_at,created_at,updated_at)
                    VALUES ('e','c','t','provider-turn.start','{}','pending','now','now','now');
            """)
        (self.source / "settings.json").write_text("{}")
        (self.source / "secrets").mkdir()
        (self.source / "secrets/private.bin").write_bytes(b"synthetic")
        (self.source / "attachments").mkdir()
        (self.source / "attachments/sample.txt").write_text("example")

    def apply(self, **flags):
        return importer.migrate(self.source, self.destination, apply=True, **flags)

    def test_history_copy_is_reversible_and_searchable(self):
        before = self.db.read_bytes()
        report = importer.migrate(self.source, self.destination)
        self.assertEqual(report["messages"], 1)
        self.assertEqual(report["skipped_unsettled_effects"], 1)
        self.assertFalse(self.destination.exists())
        self.apply()
        self.assertEqual(list(self.destination.iterdir()), [self.destination / importer.DATABASE])
        self.assertEqual(stat.S_IMODE(self.destination.stat().st_mode), 0o700)
        with closing(sqlite3.connect(self.destination / importer.DATABASE)) as db:
            count = db.execute("""SELECT count(*) FROM orchestration_v2_message_search
                                  WHERE orchestration_v2_message_search MATCH 'sample'""").fetchone()
            self.assertEqual(count, (1,))
            for name in ["auth_pairing_links", "orchestration_v2_effect_outbox"]:
                self.assertEqual(db.execute(f"SELECT count(*) FROM {name}").fetchone(), (0,))
            db.execute("UPDATE projection_projects SET title='changed'")
            db.commit()
        self.assertEqual(before, self.db.read_bytes())
        self.assertFalse((self.source / "statev2.sqlite-shm").exists())
        with self.assertRaises(ValueError):
            self.apply()

    def test_explicit_assets_and_config_only(self):
        self.apply(settings=True, assets=True)
        self.assertEqual((self.destination / "attachments/sample.txt").read_text(), "example")
        self.assertEqual((self.destination / "settings.json").read_text(), "{}")
        self.assertFalse((self.destination / "secrets").exists())

    def test_refuse_live_or_incompatible_database(self):
        sidecar = self.source / "statev2.sqlite-wal"
        sidecar.touch()
        with self.assertRaisesRegex(ValueError, "sidecars"):
            self.apply()
        sidecar.unlink()
        with closing(sqlite3.connect(self.db)) as db:
            db.execute("UPDATE effect_sql_migrations SET name='different'")
            db.commit()
        with self.assertRaisesRegex(ValueError, "ledger"):
            self.apply()
        self.assertFalse(self.destination.exists())

    def test_no_publication_if_source_changes(self):
        original = importer.import_history

        def change(source, target):
            result = original(source, target)
            (source / "settings.json").write_text('{"changed":true}')
            return result

        with patch.object(importer, "import_history", change):
            with self.assertRaisesRegex(ValueError, "changed"):
                self.apply(settings=True)
        self.assertFalse(self.destination.exists())

    def test_no_links_or_nested_output(self):
        (self.source / "attachments/link").symlink_to(self.source / "secrets/private.bin")
        with self.assertRaises(ValueError):
            self.apply(assets=True)
        with self.assertRaises(ValueError):
            importer.migrate(self.source, self.source / "copy", apply=True)

    def test_publication_never_replaces_a_racing_directory(self):
        self.destination.mkdir()
        with self.assertRaises(FileExistsError):
            importer.publish(self.source, self.destination)
        self.assertTrue(self.db.exists())


if __name__ == "__main__":
    unittest.main()
