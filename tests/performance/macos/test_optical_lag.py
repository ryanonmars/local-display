import unittest

from optical_lag import compare, tag


def stripe(sequence):
    pattern = 0xa5 | (sequence << 8) | ((sequence ^ 0xffff) << 24)
    return bytes(230 if pattern >> i & 1 else 20 for i in range(40))


class OpticalLagTest(unittest.TestCase):
    def test_guards_and_erasure(self):
        for v in (1, 115, 460, 65535):
            self.assertEqual(tag(stripe(v)), v)
        self.assertIsNone(tag(bytes(40)))
        self.assertIsNone(tag(stripe(0)))
        for i in range(40):
            bad = bytearray(stripe(73))
            bad[i] = 250 - bad[i]
            self.assertIsNone(tag(bad))

    def test_known_offset_and_duplicate_camera_samples(self):
        rows = [(stripe(i//4 + 1), stripe(max(0, (i-12)//4 + 1))) for i in range(200)]
        stats = compare(rows, 240)
        self.assertEqual(stats["matched"], 46)
        self.assertEqual(stats["screen_difference_ms"], "50.00/50.00/50.00/50.00")
        self.assertEqual(stats["receiver"]["gaps_ms"], "16.67/16.67/16.67/16.67")
        self.assertEqual(stats["receiver"]["intervals"], 45)
        self.assertEqual(stats["receiver"]["holds80"], 0)
        with self.assertRaises(ValueError):
            compare(rows + rows, 240)
        with self.assertRaises(ValueError):
            compare(rows[:12], 240)

    def test_freeze_catchup_and_unconfirmed_tail(self):
        # Source runs at 60 Hz. Receiver is 3 frames behind and repeats tag
        # 12 over five slots, then jumps straight to the current frame.
        def pair(i):
            src = i // 4 + 1
            dst = max(0, (i - 12) // 4 + 1)
            return stripe(src), stripe(12 if 12 <= dst < 17 else dst)
        rows = [pair(i) for i in range(240)]
        stats = compare(rows, 240)
        self.assertEqual(stats["source"]["holds80"], 0)
        self.assertEqual(stats["receiver"]["holds80"], 1)
        self.assertEqual(stats["receiver"]["gaps_ms"].split("/")[-1], "83.33")
        self.assertEqual(stats["recovery_ms"], "83.33/83.33/83.33/83.33")
        self.assertEqual(stats["unconfirmed_recovery"], 0)
        # Delay a later frame right before the clip ends. There are too
        # few fresh appearances left to claim recovery.
        rows[200:220] = [(a, rows[199][1]) for a, _ in rows[200:220]]
        self.assertEqual(compare(rows[:228], 240)["unconfirmed_recovery"], 1)

    def test_unknown_stripe_does_not_manufacture_a_hold_or_latency(self):
        rows = [(stripe(i//4 + 1), stripe(i//4 + 1)) for i in range(240)]
        rows[80:105] = [(a, bytes(40)) for a, _ in rows[80:105]]
        stats = compare(rows, 240)
        self.assertEqual(stats["screen_difference_ms"], "0.00/0.00/0.00/0.00")
        self.assertEqual(stats["receiver"]["holds80"], 0)
        self.assertGreater(stats["receiver"]["excluded_intervals"], 0)
        with self.assertRaises(ValueError):
            compare(rows, 0)
