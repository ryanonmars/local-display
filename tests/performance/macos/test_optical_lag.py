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
        with self.assertRaises(ValueError):
            compare(rows + rows, 240)
        with self.assertRaises(ValueError):
            compare(rows[:12], 240)
