import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

from PIL import Image

import capture_evidence as evidence
import score_capture_manifest as scorer


class CaptureEvidence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bundle = self.root / "captures"
        self.bundle.mkdir()
        self.checkout = self.root / "source"
        self.checkout.mkdir()
        self.git("init", "-q")
        fixture = self.checkout / evidence.FIXTURE
        fixture.parent.mkdir(parents=True)
        fixture.write_bytes(b"test fixture; not application data")
        self.fixture_hash = hashlib.sha256(fixture.read_bytes()).hexdigest()
        self.patch("LAUNCH_FIXTURE", self.fixture_hash)
        self.orig = self.bundle / "original.json"
        self.native = self.bundle / "native.json"
        self.output = self.bundle / "pair.json"
        self.env_path = self.bundle / "environment.json"
        self.env = {
            "platform": "Linux fixture", "displayServer": "X11", "theme": "dark",
            "fonts": ["Fake Fixture 1"], "displayScalePercent": 100, "zoomPercent": 100,
            "sizePixels": [32, 32], "frame": "client-area",
        }
        self.env_path.write_text(json.dumps(self.env))

    def patch(self, field, value):
        handle = mock.patch.object(scorer, field, value)
        handle.start()
        self.addCleanup(handle.stop)

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.checkout), *args], text=True).strip()

    def commit(self):
        self.git("add", ".")
        self.git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "test")
        return self.git("rev-parse", "HEAD")

    def record(self, side, color="black"):
        image = self.bundle / f"{side}.png"
        Image.new("RGB", (32, 32), color).save(image)
        evidence.record(side, self.checkout, image, self.env_path, self.bundle / f"{side}.json")

    def prepare(self, color="black"):
        self.patch("ORIGINAL_REF", self.commit())
        self.record("original")
        export = self.checkout / evidence.EXPORT
        export.parent.mkdir(parents=True)
        export.write_text(json.dumps({"sourceSha256": self.fixture_hash}))
        self.commit()
        self.record("native", color)

    def pair(self):
        return evidence.pair(self.orig, self.native, None, self.output)

    def test_pair_matches_standalone_scorer_and_refuses_overwrite(self):
        self.prepare()
        result = self.pair()
        self.assertTrue(result["visualScore"]["pass"])
        self.assertEqual(result["humanReview"], "required")
        self.assertEqual(result, scorer.score(self.output))
        with self.assertRaises(FileExistsError):
            self.pair()

    def test_below_threshold_keeps_a_valid_manifest(self):
        self.prepare("white")
        self.assertFalse(self.pair()["visualScore"]["pass"])
        self.assertTrue(self.output.is_file())

    def test_rejects_tampered_image(self):
        self.prepare()
        Image.new("RGB", (32, 32), "white").save(self.bundle / "native.png")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.pair()
        self.assertFalse(self.output.exists())
        self.assertEqual(len(list(self.bundle.iterdir())), 5)

    def test_rejects_dirty_checkout(self):
        self.prepare()
        (self.checkout / evidence.EXPORT).write_text("{}")
        with self.assertRaisesRegex(ValueError, "tracked changes"):
            self.record("native")

    def test_rejects_wrong_geometry(self):
        self.prepare()
        self.native.unlink()
        self.env["sizePixels"] = [32, 33]
        self.env_path.write_text(json.dumps(self.env))
        with self.assertRaisesRegex(ValueError, "screenshot dimensions"):
            self.record("native")
        self.assertFalse(self.native.exists())

    def test_rejects_reversed_receipts(self):
        self.prepare()
        with self.assertRaisesRegex(ValueError, "expected the original receipt"):
            evidence.pair(self.native, self.orig, None, self.output)
