from pathlib import Path
import tempfile
import unittest

from gop_trial import Frame, read_host, windows
import keyframe_stages as ks


def fixture(offsets, keys=()):
    """Milliseconds relative to unrelated host, receiver-read and drawable origins."""
    rows, pulled, written = [], {}, {}
    for i, offset in enumerate(offsets):
        host = 5_000_000_000 + 1_000_000 * offset
        start = 40_000_000 + 1000 * offset
        times = dict(receiver_read_elapsed_us=900 + offset * 1000, decode_start_us=start,
                     decoded_us=start + 3000, presented_us=start + 10_000)
        rows.append(Frame(i + 1, host, i in keys, 800 if i in keys else 50, 0, times))
        pulled[host] = (i in keys, 4000, host - 100_000)
        written[host] = (host // 1000 + 5500, 500)
    return rows, pulled, written


class KeyframeStageTests(unittest.TestCase):
    def test_schedule_start_is_clipped_and_idle_boundaries_are_not_pooled(self):
        schedule = "block 0 static 2 7 2.1\nblock 1 video 7 12 8.5\nfinished 12.01"
        self.assertEqual(windows(schedule, 1), [
            ("static", 3_000_000_000, 6_000_000_000),
            ("video", 8_500_000_000, 11_000_000_000)])
        for bad in (schedule.split("finished")[0], schedule.replace("12.01", "11.9"),
                    schedule.replace("8.5", "11.5"), schedule.replace("block 1", "block 2"),
                    schedule.replace("video 7", "video 6"), schedule.replace("2.1\n", "nan\n")):
            with self.assertRaises(ValueError):
                windows(bad, 1)

    def test_match_is_prior_and_cadence_conditioned_within_group(self):
        # Frame 3 is a closer match to the sync's 17 ms spacing than frame 4.
        # Syncs too close together cannot reuse the same group of controls.
        rows, _, _ = fixture([0, 90, 115, 132, 148, 255, 272, 288], [0, 6, 7])
        self.assertEqual(list(ks.matches(rows)), [(6, 3)])
        self.assertEqual(list(ks.matches(rows[3:])), [])
        rows, _, _ = fixture([0, 100, 116, 900, 916], [4])
        self.assertEqual(list(ks.matches(rows)), [])

    def test_read_gap_growth_compares_durations_and_missing_timing_is_unavailable(self):
        rows, pulled, written = fixture([0, 16], [1])
        a, b = rows
        written[b.capture] = (written[b.capture][0] + 10_000, 10_500)
        b.times["receiver_read_elapsed_us"] += 60_000
        step = ks.timings(a, b, pulled, written)
        self.assertEqual((step["write_start"], step["enqueue"], step["read"]), (16, 26, 76))
        self.assertEqual((step["read_gap_growth"], step["before_write_other"]), (50, 1))
        self.assertEqual(step["decode"], 3)
        self.assertIsNone(step["gpu"])
        b.times["receiver_read_elapsed_us"] += 2_000_000
        missing = ks.timings(a, b, pulled, written)
        self.assertIsNone(missing["read_gap_growth"])
        self.assertEqual(ks.report([(step, missing)])["read_gap_growth"], {"n": 0})

    def test_replaced_sync_in_severe_hold_is_counted_once_and_keeps_read_timing(self):
        rows, pulled, written = fixture(range(0, 289, 16), [0, 17])
        rows[17].times.pop("presented_us")
        rows[17].times["replaced_us"] = 40_350_000
        for frame in rows[17:]:
            for name in frame.times:
                if name != "replaced_us":
                    frame.times[name] += 64_000
        counts, pairs = ks.analyze_block(rows, pulled, written)
        self.assertEqual(counts["sync_first_read"], 1)
        self.assertEqual(counts["crossed_unshown_sync"], 1)
        self.assertEqual(counts["sync_at_largest_read50"], 1)
        self.assertEqual(counts["largest_read50_after_decode_under10"], 1)
        self.assertEqual(counts["holds"], 1)
        report = ks.report(pairs)
        self.assertEqual(report["drawable"]["sync_p50"], 96)
        self.assertEqual(report["drawable"]["delta_p50"], 16)
        self.assertEqual(report["read"]["difference_p95"], 64)
        rows[17].times.pop("receiver_read_elapsed_us")
        counts, _ = ks.analyze_block(rows, pulled, written)
        self.assertEqual(counts["sync_first_unknown"], 1)
        self.assertEqual(counts["complete_hold_reads"], 0)

    def test_distinguishes_admission_gap_from_raw_callback_gap(self):
        rows, pulls, writes = fixture([0, 80, 160])
        start = rows[0].capture
        callbacks = [start + ms * 1_000_000 for ms in (0, 16, 32, 48, 64, 80, 160)]
        counts, _ = ks.analyze_block(rows, pulls, writes, callbacks)
        self.assertEqual(counts["delta_first_capture"], 2)
        self.assertEqual(counts["raw_callback50"], 1)
        self.assertEqual(counts["admission50"], 1)
        with self.assertRaisesRegex(ValueError, "callback"):
            ks.analyze_block(rows, pulls, writes, callbacks[:-1])

    def test_first_gap_separates_host_wait_from_write_and_read_spacing(self):
        step = dict(capture=16, write_start=16, enqueue=16, read=16, decoded=16)
        self.assertEqual(ks.first_gap([step]), "later_or_distributed")
        for stage in ("decoded", "read", "enqueue", "write_start", "capture"):
            step[stage] = 50
            self.assertEqual(ks.first_gap([step]), stage)
        step.update(capture=16, write_start=16, enqueue=16, read=None)
        self.assertEqual(ks.first_gap([step]), "unknown")

    def test_reordered_or_unaccounted_drawables_cannot_create_holds(self):
        rows, pulls, writes = fixture([0, 16, 32])
        rows[1].times["presented_us"] -= 16_001
        with self.assertRaisesRegex(ValueError, "nonmonotonic"):
            ks.analyze_block(rows, pulls, writes)
        rows[1].times.pop("presented_us")
        with self.assertRaisesRegex(ValueError, "missing drawable"):
            ks.analyze_block(rows, pulls, writes)

    def test_legacy_unknown_outcome_breaks_interval_instead_of_inferring_a_drop(self):
        rows, pulls, writes = fixture([0, 16, 32, 120], [2])
        rows[2].times.pop("presented_us")
        counts, _ = ks.analyze_block(rows, pulls, writes, legacy=True)
        self.assertEqual(counts["unaccounted_legacy_inputs"], 1)
        self.assertEqual(counts["drawable_intervals"], 1)
        self.assertEqual(counts["holds"], 0)

    def test_external_schedule_requires_matching_writes_and_ignores_static_period(self):
        rows, pulls, writes = fixture([0, 20, 40, 260, 280, 300])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            schedule = root / "workload.log"
            schedule.write_text("block 0 scroll 5 5.05 5\nblock 1 static 5.05 5.25 5.05\n"
                                "block 2 scroll 5.25 5.3 5.25\nfinished 5.3\n")
            host = root / "host.log"
            host.write_text("".join(
                f"tag {fid} 0 1 2\n"
                f"host pulled encoded frame frame_id={fid} encode_us={pulls[fid][1]} keyframe=false\n"
                f"host wrote media frame frame_id={fid} quic_write_us={cost} capture_to_write_start_us=5000\n"
                for fid, (_, cost) in writes.items()))
            (root / "phone.csv").write_text(
                "# omitted=0\nsequence,host_capture_id,keyframe,avcc_bytes,presented_us,scene_capture_state\n"
                + "".join(f"{f.sequence},{f.capture},0,{f.size},{f.times['presented_us']},0\n" for f in rows))
            with self.assertRaisesRegex(ValueError, "phase"):
                read_host(host)
            result = ks.analyze(root, schedule, 0)
            self.assertEqual(list(result), ["scroll"])
            self.assertEqual(result["scroll"]["counts"]["blocks"], 2)
            self.assertEqual(result["scroll"]["counts"]["holds"], 0)
            host.write_text(host.read_text().replace("5000000000", "4999000000"))
            with self.assertRaisesRegex(ValueError, "unmatched"):
                ks.analyze(root, schedule, 0)
