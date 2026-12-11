import unittest

import gop_trial
import rate_matrix


def frame(i, time, size=20):
    return gop_trial.Frame(i, i * 1000, False, size, 0, {"receiver_read_elapsed_us": time})


class MatrixTests(unittest.TestCase):
    def test_peak_rate_counts_complete_payloads_on_one_clock(self):
        rows = [frame(1, 0, 500), frame(2, 99_999, 30), frame(3, 100_000, 10)]
        self.assertEqual(rate_matrix.peak_bps(rows, 100_000), 3_200)
        self.assertIsNone(rate_matrix.peak_bps(rows, 1_000_000))

    def test_statistics_exclude_partial_windows_at_both_edges(self):
        ticks = [(t, str(t)) for t in (10, 15, 20, 25, 30)]
        self.assertEqual(rate_matrix.scoped_samples(ticks, 12, 28), ["20", "25"])
        self.assertEqual(rate_matrix.scoped_samples(ticks, 22, 26), [])

    def test_join_fails_on_missing_phone_frame_even_when_file_has_sequence_continuity(self):
        rows = [frame(i, i*10) for i in (1, 2, 3, 4)]
        writes = {2000: (2, 5), 2500: (2, 5), 3000: (3, 5)}
        pulls = {k: (False, 1, k) for k in writes}
        with self.assertRaisesRegex(ValueError, "unmatched"):
            rate_matrix.checked_rows(rows, pulls, writes, 2000, 3200)
        del writes[2500]
        result = rate_matrix.checked_rows(rows, pulls, writes, 2000, 3200)
        self.assertEqual([f.times["host_write"] for f in result], [2, 3])

    def test_global_phone_trace_must_cover_both_ends_of_the_selected_phase(self):
        with self.assertRaisesRegex(ValueError, "does not cover"):
            rate_matrix.checked_rows([frame(1, 0), frame(2, 1000)], {}, {}, 1000, 3000)
