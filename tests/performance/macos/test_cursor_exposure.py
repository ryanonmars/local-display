import unittest

from cursor_exposure import exposure, envelopes, measure
from gop_trial import Frame


def frame(i, read_us, duration_us):
    start = 10_000_000 + read_us
    return Frame(i, 500_000_000_000 + i, False, 32, 0, {
        "receiver_read_elapsed_us": read_us, "decode_start_us": start,
        "decoded_us": start + duration_us, "offered_us": start + duration_us,
    })


class ExposureTests(unittest.TestCase):
    def test_residual_wait_includes_idle_time(self):
        self.assertEqual(exposure([20, 20], 200), (0.2, 2, 19))
        self.assertEqual(exposure([10], 1000), (0.01, 0.05, 0))
        with self.assertRaises(ValueError):
            exposure([20, 20], 30)

    def test_receipt_envelope_includes_write_time(self):
        lines = ["separate_cursor=true decoder_feedback=true",
                 "host wrote media frame frame_id=1 quic_write_us=10 capture_to_write_start_us=70",
                 "host decoder receipt frame_id=1 sync=false outcome=Decoded receipt_ns=150001"]
        self.assertEqual(envelopes(lines, {1}), ({1: 80001}, {1: 80}))
        for invalid in [lines[1:], lines[:-1], lines + [lines[1]], lines + [lines[2]]]:
            with self.assertRaises(ValueError):
                envelopes(invalid, {1})

    def test_no_cross_epoch_or_cross_workload_gap(self):
        a, b = frame(1, 0, 5000), frame(2, 80000, 12000)
        c, d = frame(3, 900000, 3000), frame(4, 916000, 5000)
        writes = {f.capture: (i + 50000) * 16_000_000 for i, f in enumerate((a, b, c, d))}
        text = measure([[a, b], [c, d]], writes, {a.capture: 50000})
        for fragment in ("read80=1 ", "expanded50=1 ", "previous_sync_ms=5.00/", "margin30=1"):
            self.assertIn(fragment, text)

    def test_exclude_ambiguous_traces(self):
        a, b = frame(1, 0, 5000), frame(2, 4000, 5000)
        writes = {a.capture: 0, b.capture: 5_000_000}
        with self.assertRaises(ValueError):
            measure([[a, b]], writes, {})
        del b.times["offered_us"]
        with self.assertRaises(ValueError):
            measure([[a, b]], writes, {})


if __name__ == "__main__":
    unittest.main()
