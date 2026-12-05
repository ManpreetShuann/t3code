import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import numpy as np
from PIL import Image

from visual_parity import compare, load_png


class VisualParity(unittest.TestCase):
    def setUp(self):
        self.original = np.zeros((128, 128, 3), dtype=np.uint8)
        self.original[10:20, 8:77] = 235
        self.original[50:90, 10:80, 2] = 211

    def test_identical(self):
        result = compare(self.original, self.original.copy())
        self.assertTrue(result["pass"])
        self.assertEqual(result["ssim"], 1)

    def test_large_layout_change_fails(self):
        native = np.roll(self.original, shift=34, axis=0)
        self.assertFalse(compare(self.original, native)["pass"])

    def test_color_swap_is_not_identical(self):
        native = self.original[:, :, ::-1]
        self.assertLess(compare(self.original, native)["ssim"], 1)

    def test_small_mask_has_strict_budget(self):
        native = self.original.copy()
        native[:5, :5] = 255
        self.assertEqual(compare(self.original, native, [(0, 0, 5, 5)])["ssim"], 1)
        with self.assertRaisesRegex(ValueError, "at most 1%"):
            compare(self.original, native, [(0, 0, 14, 14)])
        with self.assertRaisesRegex(ValueError, "outside"):
            compare(self.original, native, [(120, 120, 9, 9)])

    def test_reject_dimension_mismatch_and_transparency(self):
        with self.assertRaisesRegex(ValueError, "dimensions differ"):
            compare(self.original, self.original[:17])
        with tempfile.TemporaryDirectory() as directory:
            alpha = Path(directory) / "alpha.png"
            Image.new("RGBA", (32, 32)).save(alpha)
            with self.assertRaisesRegex(ValueError, "opaque RGB"):
                load_png(alpha)

    def test_cli_exit_codes_and_json(self):
        script = Path(__file__).with_name("visual_parity.py")
        with tempfile.TemporaryDirectory() as directory:
            original = Path(directory) / "original.png"
            native = Path(directory) / "native.png"
            Image.fromarray(self.original).save(original)
            Image.fromarray(np.roll(self.original, shift=34, axis=0)).save(native)
            for candidate, code in [(original, 0), (native, 1)]:
                completed = subprocess.run(
                    [sys.executable, script, original, candidate],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(completed.returncode, code, completed.stderr)
                self.assertEqual(json.loads(completed.stdout)["pass"], code == 0)


if __name__ == "__main__":
    unittest.main()
