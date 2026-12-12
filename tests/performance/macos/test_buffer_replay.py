import unittest

from buffer_replay import CAP_US, cadence, deadlines, playout
from test_recovery_replay import frame


class BufferReplayTests(unittest.TestCase):
    def test_relative_jitter_is_bounded_resets_and_cannot_delay_a_late_offer(self):
        frames = [frame(0, 1), frame(1, 90_000), frame(2, 91_000), frame(3, 92_000),
                  frame(4, 93_000), frame(5, 94_000), frame(6, 100_003), frame(40, 700_000)]
        times = deadlines(frames)
        self.assertEqual(times[1], (90_000, 90_000))
        self.assertAlmostEqual(times[-2][1] - times[-2][0], CAP_US)
        self.assertEqual(times[-1], (700_000, 700_000))
        for f in frames:
            f.capture += 10**15
        self.assertEqual(deadlines(frames), times)

    def test_latest_eligible_only_and_pending_tail_is_flushed(self):
        plan = [(0, 0), (5000, 17000), (6000, 7000), (9000, 25000)]
        trace = list(playout(plan, [i*10_000_000 for i in range(4)], 120, 0.5))
        self.assertEqual(trace, [(0, 0, 0), (1, 3, 2), (2, 3, 2), (3, 3, 3)])
        self.assertEqual(cadence([r[2] for r in trace], 120)["changes"], 2)

    def test_no_lookahead_even_when_next_offer_ends_a_long_gap(self):
        frames = [frame(i, 50_000 + 16_667*i) for i in range(10)]
        first = list(playout(deadlines(frames), [f.capture for f in frames], 60, 0.25))
        self.assertTrue(all(a == b for _, a, b in first))
        frames.append(frame(10, 330_000))
        after = list(playout(deadlines(frames), [f.capture for f in frames], 60, 0.25))
        self.assertEqual(first, after[:len(first)])
        self.assertEqual(cadence([r[2] for r in after], 60)["holds"], 1)

    def test_neither_duplicates_nor_boundary_holds_are_intervals(self):
        stats = cadence([0]*20 + [1]*6 + [2]*15, 60)
        self.assertEqual(stats["changes"], 2)
        self.assertEqual(stats["holds"], 1)
        self.assertAlmostEqual(stats["excess_ms"], 20)
        with self.assertRaises(ValueError):
            cadence([1, 1, 1], 60)

    def test_omit_an_old_eligible_picture_when_the_queue_is_full(self):
        plan = [(0, 0), (4500, 5000), (5000, 16000), (6000, 17000), (7000, 18000)]
        trace = list(playout(plan, [i*1_000_000 for i in range(5)], 120, 0.5))
        self.assertEqual(trace, [(0, 0, 0), (1, 4, 0), (2, 4, 4)])

    def test_bypass_when_a_new_offer_ends_a_stall(self):
        # A 16 ms delay after a long outage could keep a much older
        # desktop visible. Serve the freshest input on the first tick.
        trace = list(playout([(0, 0), (100_000, 116_000)], [1, 100_000_001], 120, 0.5))
        self.assertEqual(trace[-1], (12, 1, 1))
