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


class RecoveryTests(unittest.TestCase):
    def test_distinguishes_full_queue_from_dependency_skips_and_peer_requests(self):
        capture = [({"send_queue_full_drops_total": 2, "send_dependency_skips_total": 4},
                    {"send_queue_full_drops_total": 3, "send_dependency_skips_total": 9})]
        network = [({"remote_keyframe_requests_total": 0}, {"remote_keyframe_requests_total": 0})]
        context = trace.report_context(capture, network)
        self.assertIn("full sender queue drops 1", context)
        self.assertIn("sender dependency skips 5", context)
        self.assertIn("receiver keyframe requests 0", context)
        self.assertNotIn("native output overflows", context)


class KeyframeGapTests(unittest.TestCase):
    def pair(self, frame, keyframe, age):
        pull = trace.Event(frame / 1000, trace.PULL, {
            "frame_id": frame * 1_000_000, "keyframe": keyframe,
            "source_pts_ns": frame * 1_000_000, "encode_us": 21000,
        })
        write = completed(frame, age)
        write.when = (frame + age) / 1000
        return [pull, write]

    def test_gap_class_and_no_wall_clock_subtraction(self):
        events = (self.pair(100, True, 40) + self.pair(150, False, 20) +
                  self.pair(175, False, 25) + self.pair(200, True, 75))
        for event in events:
            event.when = 1.0
        gaps, periods, missing = trace.keyframe_write_gaps(events, 0, 2)
        self.assertEqual([g.endpoint for g in gaps], ["following delta", "other delta", "keyframe"])
        self.assertEqual([g.gap_ms for g in gaps], [30, 30, 75])
        self.assertEqual([g.source_gap_ms for g in gaps], [50, 25, 25])
        self.assertEqual((periods, missing), ([100], 0))

    def test_ambiguous_or_missing_metadata_breaks_pair(self):
        events = (self.pair(10, False, 0) + self.pair(20, True, 2) +
                  self.pair(20, True, 4) + self.pair(80, False, 0) +
                  self.pair(90, False, 0))
        gaps, periods, skipped = trace.keyframe_write_gaps(events, 0, 1)
        self.assertEqual(([g.gap_ms for g in gaps], periods, skipped), ([10], [], 2))

    def test_write_before_phase_does_not_inflate_first_gap(self):
        events = self.pair(10, False, 5) + self.pair(200, True, 8)
        self.assertEqual(trace.keyframe_write_gaps(events, 0.1, 1), ([], [], 0))
