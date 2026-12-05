import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from PIL import Image

from score_capture_manifest import LAUNCH_FIXTURE, LAUNCH_SCENE, ORIGINAL_REF, score


class CaptureManifest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.manifest_path = self.directory / "pair.json"
        env = {
            "platform": "Linux x86_64",
            "displayServer": "X11",
            "theme": "dark",
            "fonts": ["Inter 4.1"],
            "displayScalePercent": 100,
            "zoomPercent": 100,
            "sizePixels": [32, 32],
            "frame": "client-area",
        }
        self.manifest = {
            "version": 1,
            "scene": LAUNCH_SCENE,
            "original": {
                "path": "original.png",
                "sha256": self.image("original.png", "black"),
                "commit": ORIGINAL_REF,
                "fixtureSha256": LAUNCH_FIXTURE,
                "environment": copy.deepcopy(env),
            },
            "native": {
                "path": "native.png",
                "sha256": self.image("native.png", "black"),
                "commit": "a" * 40,
                "fixtureSha256": LAUNCH_FIXTURE,
                "environment": copy.deepcopy(env),
            },
            "masks": [],
        }

    def image(self, name, color, **settings):
        path = self.directory / name
        Image.new("RGB", (32, 32), color).save(path, **settings)
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def write(self):
        self.manifest_path.write_text(json.dumps(self.manifest), encoding="utf-8")

    def score(self):
        self.write()
        return score(self.manifest_path)

    def test_scores_with_evidence_and_human_review(self):
        result = self.score()
        self.assertTrue(result["visualScore"]["pass"])
        self.assertEqual(result["visualScore"]["ssim"], 1)
        self.assertEqual(result["evidence"], self.manifest)
        self.assertEqual(result["humanReview"], "required")

    def test_rejects_tamper_and_mismatched_environment(self):
        self.manifest["native"]["environment"]["zoomPercent"] = 125
        with self.assertRaisesRegex(ValueError, "environments differ"):
            self.score()
        self.manifest["native"]["environment"]["zoomPercent"] = 100
        self.image("native.png", "white")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.score()

    def test_rejects_false_baseline_fixture_and_dimensions(self):
        self.manifest["original"]["commit"] = "b" * 40
        with self.assertRaisesRegex(ValueError, "pinned original commit"):
            self.score()
        self.manifest["original"]["commit"] = ORIGINAL_REF
        for side in ("native", "original"):
            self.manifest[side]["fixtureSha256"] = "c" * 64
        with self.assertRaisesRegex(ValueError, "SQLite fixture"):
            self.score()
        for side in ("native", "original"):
            self.manifest[side]["fixtureSha256"] = LAUNCH_FIXTURE
            self.manifest[side]["environment"]["sizePixels"] = [33, 32]
        with self.assertRaisesRegex(ValueError, "dimensions do not match"):
            self.score()

    def test_rejects_shared_file_and_capture_outside_manifest(self):
        self.manifest["native"]["path"] = "original.png"
        with self.assertRaisesRegex(ValueError, "separate capture files"):
            self.score()
        with tempfile.TemporaryDirectory() as other:
            external = Path(other) / "external.png"
            Image.new("RGB", (32, 32)).save(external)
            self.manifest["native"]["path"] = str(external)
            with self.assertRaisesRegex(ValueError, "inside the manifest"):
                self.score()

    def test_rejects_transparent_rgb_capture_and_unjustified_mask(self):
        self.manifest["native"]["sha256"] = self.image(
            "native.png", "black", transparency=(0, 0, 0),
        )
        with self.assertRaisesRegex(ValueError, "without transparency"):
            self.score()
        self.manifest["native"]["sha256"] = self.image("native.png", "black")
        self.manifest["masks"] = [{"rectangle": [0, 0, 1, 1], "reason": ""}]
        with self.assertRaisesRegex(ValueError, "mask.reason"):
            self.score()

    def test_manifest_rejects_duplicate_keys(self):
        raw = json.dumps(self.manifest).replace('"version": 1', '"version": 2, "version": 1', 1)
        self.manifest_path.write_text(raw, encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "duplicate key: version"):
            score(self.manifest_path)

    def test_cli_distinguishes_below_threshold_and_invalid_input(self):
        self.manifest["native"]["sha256"] = self.image("native.png", "white")
        script = Path(__file__).with_name("score_capture_manifest.py")
        self.write()
        cmd = [sys.executable, str(script), str(self.manifest_path)]
        failed = subprocess.run(cmd, capture_output=True, text=True)
        self.assertEqual(failed.returncode, 1, failed.stderr)
        self.assertFalse(json.loads(failed.stdout)["visualScore"]["pass"])
        self.manifest_path.write_text("{}", encoding="utf-8")
        invalid = subprocess.run(cmd, capture_output=True, text=True)
        self.assertEqual(invalid.returncode, 2, invalid.stderr)


if __name__ == "__main__":
    unittest.main()
