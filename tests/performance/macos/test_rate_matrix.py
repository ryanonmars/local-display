import unittest

import gop_trial
import rate_matrix
import persistent_trial


def frame(i, time, size=20):
    return gop_trial.Frame(i, i * 1000, False, size, 0, {"receiver_read_elapsed_us": time})


class MatrixTests(unittest.TestCase):
    def test_severe_hold_spans_an_unshown_sync_without_summing_short_source_intervals(self):
        rows = [frame(i, i * 100) for i in range(5)]
        rows[1].keyframe = True
        for i in (0, 2, 3, 4):
            rows[i].times["presented_us"] = {0: 0, 2: 80_000, 3: 161_000, 4: 210_000}[i]
        result = rate_matrix.severe_holds(rows, [0, 30_000_000, 65_000_000, 150_000_000, None])
        self.assertEqual(result["hold80_total"], 2)
        self.assertEqual(result["hold80_sync"], 1)
        self.assertEqual(result["hold80_source80"], 1)
        self.assertEqual(result["hold80_sync_and_source50"], 0)
        self.assertEqual(result["hold80_unknown_source"], 0)
        result = rate_matrix.severe_holds(rows, [0, 60_000_000, 65_000_000, None, None])
        self.assertEqual(result["hold80_unknown_source"], 1)
        self.assertEqual(result["hold80_sync_and_source50"], 1)

    def test_fixture_ticks_join_to_source_clock_only(self):
        ticks = list(range(0, 201_000_000, 16_000_000))
        gaps = [(75_000_000, 70_000_000, 60_000_000), (100_000_000, 100_000_000, 40_000_000),
                (152_000_000, 145_000_000, 60_000_000)]
        report = persistent_trial.fixture_cadence(ticks, gaps, 1, 150_000_000)
        self.assertEqual(report["source_gaps_with_two_ticks"], 1)
        self.assertEqual(report["fixture_gap_ms_max"], 16)
        with self.assertRaisesRegex(ValueError, "workload clock"):
            persistent_trial.fixture_cadence(ticks[2:], gaps, 1, 150_000_000)

    def test_persistent_restart_requires_fresh_sync_and_matched_settings(self):
        for order in ("ABBA", "BAAB"):
            phases = [gop_trial.Phase(str(i), i * 20, (i+1) * 20, 1,
                                      "average" if policy == "A" else "capped")
                      for i, policy in enumerate(order)]
            configs = [{"window_ms": 0}] + [{"window_ms": 100 if p == "B" else 0} for p in order]
            pulled = {p.start: (True, 1, 1) for p in phases}
            persistent_trial.validate_order(phases, configs, pulled)
            with self.assertRaisesRegex(ValueError, "four fresh"):
                persistent_trial.validate_order(phases, configs[:-1], pulled)
            with self.assertRaisesRegex(ValueError, "sync"):
                persistent_trial.validate_order(phases, configs, {})
            configs[-1]["target_bps"] = 1
            with self.assertRaisesRegex(ValueError, "settings differ"):
                persistent_trial.validate_order(phases, configs, pulled)

    def test_sparse_trial_must_preserve_scheduling_hint_and_bit_budget(self):
        phases = [gop_trial.Phase(str(i), i * 20, (i+1) * 20, 60 if p else 1,
                                  "sparse" if p else "offline")
                  for i, p in enumerate([True, False, False, True])]
        configs = [{"window_ms": 0, "target_bps": 12000000} for _ in range(5)]
        pulled = {p.start: (True, 1, 1) for p in phases}
        persistent_trial.validate_order(phases, configs, pulled)
        for i in (1, 4):
            configs[i]["target_bps"] //= 2
        with self.assertRaisesRegex(ValueError, "settings"):
            persistent_trial.validate_order(phases, configs, pulled)
        phases[0].gop = 1
        with self.assertRaisesRegex(ValueError, "configuration"):
            persistent_trial.validate_order(phases, configs, pulled)

    def test_unobservable_drawables_invalidate_comparison(self):
        report = dict(presented_us_count=10, offer_to_drawable_count=10, acquire_count=10,
                      submit_us_count=10, offer_to_draw_count=10, skipped_count=0,
                      inputs=12, decoded_us_count=12, replaced_us_count=2, render_failed_us_count=0,
                      gpu_count=10, recording_active_frames=0, recording_unknown_frames=0,
                      missing_present_outcomes=0, presented_us_reordered=0)
        persistent_trial.validate_outcomes(report)
        for field, value in (("gpu_count", 9), ("recording_active_frames", 1),
                             ("decoded_us_count", 11), ("replaced_us_count", 0),
                             ("missing_present_outcomes", 1)):
            with self.assertRaises(ValueError):
                persistent_trial.validate_outcomes({**report, field: value})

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
