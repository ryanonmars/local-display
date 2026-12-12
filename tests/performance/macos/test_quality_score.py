"""Check text contrast and temporal scores on a known NV12 stripe pattern."""
import csv
import math
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest


class QualityScoreTest(unittest.TestCase):
    def test_stream_peak_includes_picture_bursts_outside_scored_tail(self):
        summarize = runpy.run_path(str(Path(__file__).with_name("encoder-quality.py")))["summarize_stream"]
        history = [dict(frame=str(i), key=str(int(i % 6 == 0)), bytes=str(b))
                   for i, b in enumerate([10, 1, 1, 1, 1, 10, 3, 2, 1, 1, 1, 1])]
        result = summarize(history)
        self.assertEqual((result["pictures"], result["syncs"], result["last_sync"]), (12, 2, 6))
        self.assertEqual(result["peak_six_bytes"], 24)
        history[0]["key"] = "0"
        with self.assertRaisesRegex(ValueError, "sync"):
            summarize(history)

    def test_final_reference_loop_keeps_stream_ordinals_and_requires_full_history(self):
        align = runpy.run_path(str(Path(__file__).with_name("encoder-quality.py")))["align_tail"]
        encoded = [dict(frame=str(i), key=str(int(i % 3 == 0))) for i in range(4)]
        scores = [dict(frame="0", contrast="91"), dict(frame="1", contrast="72")]
        tail = align(encoded, scores, 2, 2)
        self.assertEqual(tail, [dict(frame="2", key="0", contrast=91.0),
                                dict(frame="3", key="1", contrast=72.0)])
        self.assertEqual(align(encoded[:2], scores, 2, 1)[0]["frame"], "0")
        with self.assertRaisesRegex(ValueError, "count"):
            align(encoded[1:], scores, 2, 2)
        with self.assertRaisesRegex(ValueError, "history"):
            align([encoded[1], *encoded[1:]], scores, 2, 2)
        with self.assertRaisesRegex(ValueError, "alignment"):
            align(encoded, scores[::-1], 2, 2)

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
