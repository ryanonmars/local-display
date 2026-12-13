import contextlib
import io
from pathlib import Path
import tempfile
import unittest

import gop_trial as trial


class GOPTrialTests(unittest.TestCase):
    def test_receiver_schedule_counts_unique_presentations_separately(self):
        rows = [
            trial.Frame(1, 100_000_000, True, 10, 0,
                        {"decode_start_us": 10_000, "decoded_us": 11_000,
                         "submit_us": 12_000, "presented_us": 20_000}),
            trial.Frame(2, 100_000_000, False, 10, 0,
                        {"decode_start_us": 21_000, "decoded_us": 22_000,
                         "submit_us": 23_000, "presented_us": 36_000}),
            trial.Frame(3, 200_000_000, False, 10, 0,
                        {"decode_start_us": 80_000, "decoded_us": 81_000, "replaced_us": 83_000}),
            trial.Frame(4, 300_000_000, False, 10, 0,
                        {"decode_start_us": 90_000, "decoded_us": 91_000, "submit_us": 93_000, "skipped": 1}),
            trial.Frame(5, 700_000_000, False, 10, 0,
                        {"decode_start_us": 100_000, "decoded_us": 101_000, "submit_us": 120_000}),
        ]
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            trial.summarize_receiver_schedule([("scroll", 0, 500_000_000),
                                               ("video", 500_000_000, 1_000_000_000)], rows)
        self.assertIn("4 inputs (8.00 fps)", output.getvalue())
        self.assertIn("submit_us: 2 unique (4.00 fps), interval ms 81.00", output.getvalue())
        self.assertIn("presented_us: 1 unique (2.00 fps)", output.getvalue())
        self.assertIn("Frames replaced before submission: 1", output.getvalue())
        self.assertIn("Zero-timestamp presentation callbacks: 1. Missing callbacks: 0.", output.getvalue())
        self.assertIn("presented_us: unavailable", output.getvalue())
        self.assertIn("Zero-timestamp presentation callbacks: 0. Missing callbacks: 1.", output.getvalue())

    def test_drawable_recovery_uses_elapsed_times_and_requires_five_fresh_frames(self):
        def rows(times):
            return [trial.Frame(i, 8_000_000_000 + host * 1_000_000, False, 1, 0,
                                {"presented_us": 2_000_000_000 + device * 1000})
                    for i, (host, device) in enumerate(times, 1)]

        # The first catch-up attempt only stays within budget for one draw.
        samples = [(0, 0), (16, 100), (100, 116), (117, 147)]
        samples += [(160 + i * 16, 165 + i * 16) for i in range(5)]
        self.assertEqual(list(trial.drawable_recovery(rows(samples))), [(100, 84, 165)])
        self.assertEqual(list(trial.drawable_recovery(rows(samples[:-1]))), [(100, 84, None)])
        self.assertEqual(list(trial.drawable_recovery(rows([(0, 0), (0, 100)]))), [(100, None, None)])
        self.assertEqual(list(trial.drawable_recovery(rows([(0, 0), (2050, 2050)]))), [(2050, None, None)])

    def test_device_presentation_preserves_stalls_across_replaced_keyframe(self):
        rows = [trial.Frame(i, i * 1_000_000, i in (2, 5), 10, 0, t)
                for i, t in enumerate([{"presented_us": 10_000}, {}, {"presented_us": 100_000},
                                        {"presented_us": 116_000}, {"presented_us": 196_000},
                                        {"presented_us": 200_000}, {"presented_us": 220_000}], 1)]
        g, reordered = trial.gaps_by_keyframe(rows, "presented_us")
        self.assertEqual(reordered, 0)
        self.assertEqual(g["crossed sync"], [(90, 100_000)])
        self.assertEqual(g["sync"], [(80, 196_000)])
        self.assertEqual(g["delta +1"], [(4, 200_000)])
        self.assertEqual(g["delta +2"], [(16, 116_000), (20, 220_000)])

    def test_join_uses_each_endpoints_own_clock(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            host = path / "host"
            host.write_text(
                "gop_trial phase=0 start_frame_id=11000000000 gop_seconds=2 rate=average\n"
                "host wrote media frame frame_id=12000000000 quic_write_us=20000 capture_to_write_start_us=30000\n"
                "host pulled encoded frame frame_id=12000000000 encode_us=20000 keyframe=false\n"
                "host wrote media frame frame_id=12016000000 quic_write_us=70000 capture_to_write_start_us=34000\n"
                "host pulled encoded frame frame_id=12016000000 encode_us=30000 keyframe=true\n"
                "gop_trial end_frame_id=14000000000\n")
            phone = path / "phone"
            phone.write_text(
                "# omitted=0\n"
                "sequence,host_capture_id,receiver_read_elapsed_us,keyframe,avcc_bytes,decode_start_us,decoded_us,"
                "submit_us,presented_us,scene_capture_state\n"
                "1,12000000000,10000,0,30,3100010000,3100012000,3100012222,3100040000,0\n"
                "2,12016000000,90000,1,300,3100090000,3100094000,3100094333,3100124000,0\n")
            phases, pulls, writes = trial.read_host(host)
            rows = trial.read_phone(phone)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                trial.summarize(phases[0], rows, pulls, writes, 0)
            self.assertIn("70.00/70.00/70.00/70.00", out.getvalue())
            self.assertIn("80.00/80.00/80.00/80.00", out.getvalue())
            self.assertIn("84.00/84.00/84.00/84.00", out.getvalue())
            self.assertIn("{'0': 2}", out.getvalue())
            phone.write_text(phone.read_text().replace("# omitted=0", "# omitted=1"))
            with self.assertRaisesRegex(ValueError, "omitted"):
                trial.read_phone(phone)
            host.write_text(host.read_text().split("gop_trial end_frame_id=")[0])
            with self.assertRaisesRegex(ValueError, "end marker"):
                trial.read_host(host)

    def test_pool_does_not_count_time_between_blocks_as_a_stall(self):
        phases = [trial.Phase("a", 0, 100_000_000, 1, "average"),
                  trial.Phase("b", 500_000_000, 700_000_000, 1, "average")]
        times = [1, 2, 510, 600]
        rows = [trial.Frame(i, ms * 1_000_000, i % 2 == 0, 10, 0,
                            {stage: ms * 1000 for stage in trial.STAGES})
                for i, ms in enumerate(times, 1)]
        groups, periods, _, stalls, _, outcomes = trial.pooled(phases, rows, ["a", "b"], 0)
        self.assertEqual(groups["presented_us"]["near sync"], [1, 90])
        self.assertEqual((periods, stalls), ([], []))
        self.assertEqual(outcomes["inputs"], 4)

    def test_midpoint_uses_source_time_and_actual_drawable_outputs(self):
        frames = [
            trial.Frame(i, capture, is_key, 10, 0, {"presented_us": stamp} if stamp else {})
            for i, (capture, is_key, stamp) in enumerate(
                [(10, True, 300_000), (100, False, 380_000), (110, False, None),
                 (120, False, 400_000), (210, True, 520_000)], 1)
        ]
        self.assertEqual(trial.midpoint_presentations(frames), [20])

    def test_off_sync_holds_compare_same_clock_and_exclude_sync(self):
        frames = [trial.Frame(i, i * 100_000_000, i == 3, 1, 0,
                              {"presented_us": 500_000 + i * 83_333,
                               "receiver_read_elapsed_us": 100 + i * 70_000})
                  for i in range(1, 4)]
        pulls = {f.capture: (f.keyframe, 0, i * 66_666_666) for i, f in enumerate(frames)}
        holds = list(trial.off_sync_holds(frames, pulls, {}, 80))
        self.assertEqual(len(holds), 1)
        self.assertEqual(holds[0]["input_steps"], 1)
        self.assertAlmostEqual(holds[0]["source_pts_ms"], 66.666666)
        self.assertEqual(holds[0]["read_ms"], 70)
        self.assertIsNone(holds[0]["write_ms"])
