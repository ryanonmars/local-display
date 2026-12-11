"""Run with python3 -m unittest discover -s tests/performance/macos."""
import importlib.util
from pathlib import Path
import sys
import unittest

spec = importlib.util.spec_from_file_location("sender_trace", Path(__file__).with_name("sender-trace.py"))
trace = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = trace
spec.loader.exec_module(trace)


def completed(capture_ms, write_age_ms):
    return trace.Event(0, trace.WRITE, {
        "frame_id": capture_ms * 1_000_000,
        "capture_to_write_start_us": write_age_ms * 1000,
        "quic_write_us": 0,
    })


class WriteFreshnessTests(unittest.TestCase):
    def test_integrates_staleness_across_silence_and_catchup(self):
        # The first frame finishes at 110 and crosses 50 ms of age at 150.
        # It is superseded at 200. The next is superseded at 215.
        peaks, stale, span, worst = trace.write_freshness(
            [completed(100, 10), completed(180, 20), completed(210, 5)])
        self.assertEqual(peaks, [100, 35])
        self.assertEqual((stale, span), (50, 105))
        self.assertEqual(worst[:3], (90, 80, 20))

    def test_age_already_over_budget_when_written(self):
        _, stale, span, _ = trace.write_freshness([completed(10, 70), completed(80, 20)])
        self.assertEqual((stale, span), (20, 20))

    def test_missing_measurement_breaks_interval(self):
        peaks, _, span, _ = trace.write_freshness(
            [completed(100, 5), trace.Event(0, trace.WRITE, {}), completed(200, 5)])
        self.assertEqual((peaks, span), ([], 0))
