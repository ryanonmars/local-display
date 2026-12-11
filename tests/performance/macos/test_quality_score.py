"""Check text contrast and temporal scores on a known NV12 stripe pattern."""
import csv
import math
from pathlib import Path
import subprocess
import tempfile
import unittest


class QualityScoreTest(unittest.TestCase):
    def test_reference_motion_and_varying_reconstruction_error(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            score = root / "quality-score"
            subprocess.run(["cc", "-O2", str(Path(__file__).with_name("quality-score.c")),
                            "-lm", "-o", score], check=True)
            width, height = 1920, 1080
            chroma = bytes([128]) * (width * height // 2)

            def frame(left, right):
                return bytes([left, right]) * (width * height // 2) + chroma

            reference = root / "source.nv12"
            reference.write_bytes(frame(32, 224) + frame(224, 32) + frame(32, 224))
            decoded = frame(32, 224) + frame(224, 32) + frame(96, 160)
            out = subprocess.run([score, str(height), "3", reference], input=decoded,
                                 stdout=subprocess.PIPE, check=True)
            a, b, c = csv.DictReader(out.stdout.decode().splitlines())
            self.assertTrue(math.isnan(float(a["light_temporal_mae"])))
            for row in (a, b):
                self.assertEqual(float(row["light_edge75_pct"]), 100)
                self.assertEqual(float(row["light_ssim_Y"]), 1)
            self.assertEqual(float(b["light_temporal_mae"]), 0)
            self.assertEqual(float(c["light_edge75_pct"]), 0)
            self.assertEqual(float(c["light_temporal_mae"]), 64)
