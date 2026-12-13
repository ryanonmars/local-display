import json
import runpy
import unittest
from argparse import Namespace
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import receiver_trial as runner
from trial_summary import block_report, geometry_times, receiver_hold
from test_keyframe_stages import fixture
from trial_summary import MotionPool, document_times, check_matched, probes, resources, settings, span_gaps


class ReceiverTrials(unittest.TestCase):
    def test_load_probe_checks_capture_clock_padding_and_order(self):
        from load_probe import validate_markers
        frames, _, _ = fixture([0, 5000, 14999, 15000, 25000])
        rows = []
        for frame, block, padding in zip(frames, [0, 1, 2, 3, 5], [0, 32000, 32000, 0, 32000]):
            frame.size += padding
            rows.append((frame.capture, block, padding))
        self.assertEqual(validate_markers(rows, frames, "ABBA"), frames[0].capture)
        for bad in [rows[:-1], list(reversed(rows)), rows[:1] + [(frames[1].capture, 1, 0)] + rows[2:]]:
            with self.assertRaises(ValueError):
                validate_markers(bad, frames, "ABBA")
        with self.assertRaises(ValueError):
            validate_markers(rows, frames, "BAAB")

    def test_pressure_blocks_require_receipts_and_only_allow_a_tail_at_stop(self):
        from load_probe import pressure_blocks, report
        frames, _, _ = fixture(range(0, 45001, 1000))
        lines = []
        for f in frames:
            block = (f.capture - frames[0].capture) // 5_000_000_000
            padding = 32000 if "ABBA"[block % 4] == "B" else 0
            f.size += padding
            lines.append(f"load trial frame_id={f.capture} block={block} added={padding}\n")
            lines.append(f"host decoder receipt frame_id={f.capture} sync=false outcome=Decoded "
                         f"receipt_ns={f.capture + 40_000_000}\n")
        with TemporaryDirectory() as folder, patch("load_probe.read_phone", return_value=frames):
            run = Path(folder) / "run"
            run.mkdir()
            run.with_suffix(".log").write_text("block 0 scroll 5 50 5\nfinished 50\n")
            host = run / "host.log"
            host.write_text("".join(lines) + "load trial frame_id=51000000000 block=9 added=32000\n")
            data = pressure_blocks(run, "ABBA")
            self.assertEqual(report(data)["severe"], 20)  # includes cross-arm gaps
            self.assertEqual(report(data)["feedback_age"], "40.00/40.00/40.00/40.00")
            host.write_text("".join(lines[:41] + lines[42:]))  # one missing receipt
            with self.assertRaisesRegex(ValueError, "missing decoder receipt"):
                pressure_blocks(run, "ABBA")
            host.write_text("".join(lines) + lines[0])
            with self.assertRaisesRegex(ValueError, "in-flight"):
                pressure_blocks(run, "ABBA")

    def test_router_only_probe_parses_rtt_separately_from_sequence_and_never_starts_display(self):
        main = runpy.run_path(str(Path(__file__).with_name("display-route.py")))["main"]
        with patch.dict(main.__globals__, gateway=lambda: ("en7", "192.168.1.1")), \
                patch("sys.argv", ["display-route.py", "--observe", "3"]), \
                patch("subprocess.Popen") as popen, patch("builtins.print") as out:
            popen.return_value.stdout = ["icmp_seq=0 ttl=64 time=2.5 ms",
                                         "icmp_seq=1 ttl=64 time=86.0 ms",
                                         "icmp_seq=2 ttl=64 time=3.5 ms"]
            popen.return_value.returncode = 0
            main()
            popen.assert_called_once()
            result = json.loads(out.call_args.args[0])
            self.assertEqual(result["rtt_ms"], "3.50/86.00/86.00/86.00")
            self.assertEqual(result["late_runs"], 1)
            self.assertEqual(result["missing"], 0)

    def test_router_observation_counts_delayed_runs_without_assuming_a_period(self):
        observe = runpy.run_path(str(Path(__file__).with_name("display-route.py")))["observation"]
        # Batch arrivals and a reordered reply. Use one onset per run of
        # delayed probes, independent of the reply order or the size of a stall.
        rows = [(1.110, 1, 60.), (1.113, 0, 113.), (1.125, 2, 25.),
                (1.150, 3, 1.), (1.300, 4, 90.)]
        result = observe(rows, 5)
        self.assertEqual(result["late_replies"], 3)
        self.assertEqual(result["late_runs"], 2)
        self.assertEqual(result["onset_spacing_ms"], "210.00/210.00/210.00/210.00")
        self.assertEqual(result["missing"], 0)
        self.assertEqual(observe([(1., 0, 2.)], 1)["onset_spacing_ms"], "unavailable")
        # A missing reply breaks the observation. Do not bridge it or
        # report a long period from incomplete data.
        incomplete = observe([rows[1], rows[4]], 6)
        self.assertEqual(incomplete["onset_spacing_ms"], "unavailable")
        self.assertEqual(incomplete["missing"], 4)
        with self.assertRaises(ValueError):
            observe([], 20)

    def test_pointer_motion_is_an_explicit_single_run_on_a_verified_route(self):
        args = Namespace(work="interaction", drive_pointer=Path(__file__), expect_interface="en0",
                         defaults=True, untraced=False, cycles=1, height=[1440], seconds=14,
                         settle_seconds=8, order=None)
        runner.check_pointer_trial(args)
        blocks = runner.schedule(args)
        self.assertEqual(blocks, [("static", 8), ("pointer", 16), ("scroll", 14),
                                  ("movement", 14), ("video", 14), ("tags", 14)])
        args.settle_seconds = 75
        self.assertEqual(runner.schedule(args), [("static", 75)] + blocks[1:])
        for field, value in [("drive_pointer", None), ("expect_interface", None),
                             ("defaults", False), ("height", [1080, 1440]), ("cycles", 2),
                             ("work", "quick")]:
            with patch.object(args, field, value), self.assertRaises(ValueError):
                runner.check_pointer_trial(args)
        args.work, args.drive_pointer, args.settle_seconds = "quick", None, None
        runner.check_pointer_trial(args)
        self.assertNotIn("pointer", dict(runner.schedule(args)))

    def test_cursor_clock_requires_completion_and_never_counts_motion_as_frames(self):
        from trial_summary import pointer_times
        log = "motion_ns=10000000\nmotion_ns=18000000\nmotion_ns=26000000\npointer probe complete\n"
        stats = pointer_times(log, 0, 28000000, [5000000, 12000000, 19000000, 29000000])
        self.assertEqual(stats["moves"], 3)
        self.assertEqual(stats["enqueues"], 2)
        self.assertEqual(stats["host_enqueue_gap_ms"], "7.00/7.00/7.00/7.00")
        self.assertNotIn("presented", stats)
        self.assertNotIn("enqueues", pointer_times(log, 0, 28000000, None))
        for invalid in [log.split("pointer")[0], log.replace("18000000", "10000000"), ""]:
            with self.assertRaises(ValueError):
                pointer_times(invalid, 0, 28000000, None)

    def test_requested_tag_readback_cannot_silently_fall_back_to_frame_counts(self):
        rows, pulled, written = fixture([0, 16])
        with TemporaryDirectory() as directory, patch.object(runner, "read_phone", return_value=rows), \
             patch.object(runner, "read_events", return_value=(None, None, pulled, written)):
            run = Path(directory)
            schedule = run / "schedule"
            schedule.write_text("block 0 scroll 2 9 2.0\nfinished 9.0")
            host = run / "host.log"
            tags = [f"tag {r.capture} {r.sequence} 0 0\n" for r in rows]
            host.write_text(tags[0])
            self.assertEqual(runner.validate(run, schedule), 2)
            with self.assertRaisesRegex(ValueError, "tag"):
                runner.validate(run, schedule, require_tags=True)
            host.write_text("".join(tags))
            self.assertEqual(runner.validate(run, schedule, require_tags=True), 2)

    def test_lan_probe_uses_the_actual_wifi_interface(self):
        for output in ["", "Hardware Port: Ethernet\nDevice: en0",
                       "Hardware Port: Wi-Fi\nDevice: en0\nHardware Port: Wi-Fi\nDevice: en1"]:
            with patch.object(runner.sp, "check_output", return_value=output), self.assertRaises(RuntimeError):
                runner.wifi_interface()
        with patch.object(runner.sp, "check_output", return_value="Hardware Port: Wi-Fi\nDevice: en5\n"):
            self.assertEqual(runner.wifi_interface(), "en5")

    def test_lock_evidence_only_counts_an_explicit_console_flag(self):
        def session(active, locked):
            return {"kCGSSessionOnConsoleKey": active, "CGSSessionScreenIsLocked": locked}
        for sessions, expected in [
            ([], "unknown"), ([{}], "unknown"), ([session(False, True)], "unknown"),
            ([session(True, True)], "yes"), ([session(True, False)], "no"),
            ([session(True, False), session(True, True)], "unknown"),
            ([session(True, False), session(False, True)], "no"),
        ]:
            self.assertEqual(runner.console_lock_flag(sessions), expected)

    def test_wifi_requires_media_on_wifi_not_only_discovery(self):
        rows = ("display-desktop.99,,5000,3000000,\n"
                "udp4 *:5353<->*:*,en4,20,50,\n"
                "udp4 *:45820<->*:*,en11,4980,2999950,\n")
        for invalid in (rows, "", rows.replace("45820", "10000"),
                        rows.replace("en11", "en4").replace("2999950", "0")):
            with self.assertRaises(RuntimeError):
                runner.wifi_media_bytes(invalid, "en4", 45820)
        self.assertEqual(runner.wifi_media_bytes(rows, "en11", 45820), 2999950)

    def test_stop_only_signals_the_exact_trial_process(self):
        exe = Path("/dev/Local Display.app/Contents/MacOS/display-desktop")
        with patch.object(runner, "host_pid", return_value=12), \
             patch.object(runner.sp, "run") as probe, patch.object(runner.os, "kill") as kill:
            runner.stop_trial(exe, None)
            runner.stop_trial(exe, 10)
            probe.assert_not_called()
            for suffix in ("", " --design-preview", " --trial-offer-extra"):
                probe.return_value = SimpleNamespace(returncode=0, stdout=f"{exe}{suffix}\n")
                with self.assertRaisesRegex(RuntimeError, "refusing"):
                    runner.stop_trial(exe, 12)
            kill.assert_not_called()
            probe.return_value = SimpleNamespace(returncode=0, stdout=f"{exe} --trial-offer auto x\n")
            runner.stop_trial(exe, 12)
            kill.assert_called_once_with(12, runner.signal.SIGTERM)

    def test_pool_matches_only_prior_deltas_in_the_same_trimmed_window(self):
        pool = MotionPool()
        # The second window has no local delta 100 ms clear of both
        # the window start and the sync. It must not borrow the first.
        for offsets, keys in ((range(0, 241, 20), [12]), ([500, 520, 540], [2])):
            rows, pulled, written = fixture(offsets, keys)
            last = rows[-1].times
            last["presented_us"] += 60_000
            pool.add(rows, pulled, written, .3)
        report = pool.report()
        self.assertEqual(report["sync_inputs"], 2)
        self.assertEqual(report["matched"]["drawable"]["n"], 1)
        self.assertEqual(report["matched"]["drawable"]["difference_p50"], 60)
        self.assertEqual(report["matched"]["capture"]["difference_p50"], 0)

    def test_gap_peaks_join_by_input_even_across_replaced_sync(self):
        rows, pulled, written = fixture([0, 16, 81, 98, 115], [1, 4])
        rows[1].times["replaced_us"] = rows[1].times.pop("presented_us")
        handoffs = {rows[1].capture: {"pull_trace": 53.21}}
        timestamps = sorted([r.capture for r in rows] + [rows[1].capture + 10_000_000])
        a, b = block_report(rows, pulled, written, {}, handoffs, timestamps)["events"]
        self.assertEqual((a["first"], a["last"], a["sync"], a["between_complete"]),
                         (2, 3, [2], 2))
        self.assertEqual(a["peak_and_input"]["pull_trace"], (53.21, 2))
        self.assertEqual(a["peak_and_input"]["capture"], (65, 3))
        # Even a replaced frame was available to decode. Counting to the
        # next visible input would incorrectly attribute 71 ms to starvation.
        self.assertEqual(a["next_decode_start_ms"], 6)
        self.assertEqual(a["first_decoded_ms"], 9)
        self.assertEqual((b["drawable_ms"], b["sync"], b["between_complete"]), (17, [5], 0))
        self.assertNotIn("pull_trace", b["peak_and_input"])
        with self.assertRaisesRegex(ValueError, "coverage"):
            block_report(rows, pulled, written, {}, handoffs, timestamps[:-1])
        self.assertIsNone(block_report(rows, pulled, written, {}, {})["events"][0]["between_complete"])

    def test_next_decode_can_already_be_in_progress_or_have_no_trace(self):
        rows, pulled, written = fixture([0, 6, 100], [1])
        events = block_report(rows, pulled, written, {}, {})["events"]
        self.assertEqual([e["next_decode_start_ms"] for e in events], [-4, 84])
        self.assertEqual([e["first_decoded_ms"] for e in events], [-1, 87])
        del rows[-1].times["decode_start_us"]
        self.assertIsNone(block_report(rows, pulled, written, {}, {})["events"][-1]["next_decode_start_ms"])

    def test_first_decoded_uses_only_recorded_output_inside_this_gap(self):
        rows, pulled, written = fixture([0, 16, 100, 116])
        rows[1].times.pop("presented_us")
        rows[1].times.pop("decoded_us")
        rows[1].times["skipped"] = 1
        def first_ready():
            return block_report(rows, pulled, written, {}, {})["events"][0]["first_decoded_ms"]
        self.assertEqual(first_ready(), 93)
        del rows[2].times["decoded_us"]
        self.assertIsNone(first_ready())

    def test_trace_writer_requires_drain_no_loss_and_matching_intervention(self):
        log = "trial_trace writer=worker\ntrial_trace complete lost=0\n"
        delay = "trial_trace injected_pull=240\n"
        runner.check_trace_writer(log, "worker", False)
        runner.check_trace_writer(delay + log, "worker", True)
        for bad in (log.replace("worker", "inline"), log.replace("lost=0", "lost=1"),
                    log.split("complete")[0], delay + log, log + log):
            with self.assertRaisesRegex(ValueError, "incomplete"):
                runner.check_trace_writer(bad, "worker", False)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            runner.check_trace_writer(log, "worker", True)

    def test_receiver_stream_credit_checked_before_offer(self):
        for kib in [512, 1024]:
            args = runner.receiver_launch(kib, False)
            self.assertIn('{"LOCAL_DISPLAY_TRIAL_FULL_CREDIT":"%d"}' % int(kib == 1024), args)
            self.assertNotIn("--fresh-drawables", args)
            line = f"FRAME_PACING_TRACE ready schema=2 capacity=126000 credit_kib={kib}"
            self.assertTrue(runner.ready(line, kib))
            self.assertFalse(runner.ready("launched", kib))
            with self.assertRaises(RuntimeError):
                runner.ready(line, 1536-kib)
        with self.assertRaises(ValueError):
            runner.receiver_launch(2048, True)

    def test_pool_resets_timestamps_and_counts_unshown_sync_once(self):
        pool = MotionPool()
        for offsets in ([0, 16, 90], [0, 17, 34, 51]):
            rows, pulled, written = fixture(offsets, [1])
            if len(rows) == 3:
                rows[1].times["replaced_us"] = rows[1].times.pop("presented_us")
            pool.add(rows, pulled, written, 0.1)
        result = pool.report()
        self.assertEqual(result["drawable"], "17.00/90.00/90.00/90.00")
        self.assertEqual(result["capture_to_drawable_floor"], "15.00/15.00/15.00/15.00")
        self.assertEqual(result["presented"], 6)
        self.assertEqual(result["drawable_fps"], 30)
        self.assertEqual(result["sync_holds80"], 1)
        self.assertEqual(result["sync_inputs"], 2)
        self.assertEqual(result["unconfirmed_recovery"], 1)

    def test_receipt_bounds_do_not_assume_matching_clocks(self):
        rows, pulled, written = fixture([0, 17, 35], [0])
        receipts = {r.capture: r.capture + 14_000_000 for r in rows}
        pool = MotionPool()
        pool.add(rows, pulled, written, .05, receipts)
        self.assertEqual(pool.report()["capture_to_drawable_ceiling"], "21.00/21.00/21.00/21.00")
        receipts.pop(rows[1].capture)
        with self.assertRaisesRegex(ValueError, "missing"):
            MotionPool().add(rows, pulled, written, .05, receipts)
        receipts[rows[1].capture] = rows[1].capture
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            MotionPool().add(rows, pulled, written, .05, receipts)

    def test_document_updates_only_count_new_valid_guarded_content(self):
        rows, _, written = fixture([0, 17, 34], [0])
        source = "document_clock=timer\nupdates_ns=4990000000,5020000000"
        tags = {r.capture: (tag,0,0) for r,tag in zip(rows, [1,1,2])}
        def measure():
            return document_times(source, tags, rows, rows[0].capture, rows[-1].capture+1, written, {})
        result = measure()
        self.assertEqual((result["captured"], result["shown"]), (2,2))
        self.assertEqual(result["gap"], "34.00/34.00/34.00/34.00")
        for invalid in (0,2,3):
            tags[rows[0].capture] = (invalid,0,0)
            with self.assertRaisesRegex(ValueError, "marker"):
                measure()

    def test_geometry_timing_separates_timer_from_actual_changes(self):
        trace = ("geometry_clock=display\nupdates_ns=1,2,3,4,5,6\n"
                 "geometry_ns=1,2,4,6")
        stats = geometry_times(trace, 2, 6)
        self.assertEqual((stats["clock"], stats["updates"], stats["geometry"]),
                         ("display", 4, 2))
        with self.assertRaisesRegex(ValueError, "unknown geometry"):
            geometry_times(trace + ",7", 2, 6)
        with self.assertRaisesRegex(ValueError, "unordered"):
            geometry_times(trace + ",5", 2, 6)
        with self.assertRaisesRegex(ValueError, "insufficient"):
            geometry_times(trace, 3, 6)
        with self.assertRaisesRegex(ValueError, "clock"):
            geometry_times(trace.replace("display", "unknown"), 2, 6)

    def test_downstream_pause_does_not_claim_the_first_stale_picture_as_recovery(self):
        rows, _, _ = fixture([0, 16, 33, 348, 365, 382, 399, 416], [0])
        with self.assertRaisesRegex(ValueError, "missing"):
            receiver_hold(rows, ordinal=2)
        rows[1].times["decoded_us"] += 300000
        rows[1].times["presented_us"] += 300000
        rows[2].times.pop("presented_us")
        report = receiver_hold(rows, ordinal=2)
        self.assertEqual(report["inputs_in_300ms_source_window"], 2)
        self.assertEqual(report["stale_presentations"], 1)
        self.assertEqual(report["after_held_decode_ms"], 39)
        self.assertIsNone(receiver_hold(rows[:-1], ordinal=2)["after_held_decode_ms"])

    def test_idle_repair_requires_identical_source_and_a_new_draw(self):
        rows, _, _ = fixture([0, 2000, 2034], [0, 2])
        step = rows[1].capture - 10_000_000
        rows[1].times.pop("decoded_us")
        rows[1].times.pop("presented_us")
        log = "\n".join(f"host decoder receipt frame_id={rows[min(i, 1)].capture} "
                        f"sync={str(rows[i].keyframe).lower()} outcome={state}"
                        for i, state in enumerate(("Decoded", "RequestSync", "Decoded")))
        with self.assertRaises(ValueError):
            runner.confirm_idle_repair(rows, log, step)
        rows[2].capture = rows[1].capture
        self.assertEqual(runner.confirm_idle_repair(rows, log, step)["failure_to_draw_ms"], 44)
        with self.assertRaises(ValueError):
            runner.confirm_idle_repair(rows, log, step - 300_000_000)
        rows[2].times.pop("presented_us")
        with self.assertRaises(ValueError):
            runner.confirm_idle_repair(rows, log, step)

        rows[2].times.update(skipped=1, submit_us=42_040_000, completion_us=42_044_000)
        missing = runner.confirm_idle_repair(rows, log, step)
        self.assertFalse(missing["presentation_confirmed"])
        self.assertIsNone(missing["failure_to_draw_ms"])
        self.assertEqual(missing["failure_to_decode_ms"], 37)

    def test_repair_probe_requires_recovery_and_a_new_draw(self):
        rows, _, _ = fixture(range(0, 170, 17), [0, 2])
        rows[1].times = {}
        events = [f"host decoder receipt frame_id={row.capture} sync={str(row.keyframe).lower()} outcome={state}"
                  for row, state in zip(rows, ("Decoded", "RequestSync", "Decoded"))]
        log = "\n".join(events)
        self.assertEqual(runner.confirm_repair(rows, log, ordinal=2)["gap_ms"], 34)
        with self.assertRaises(ValueError):
            runner.confirm_repair(rows, log.replace("sync=true", "sync=false"), ordinal=2)
        with self.assertRaises(ValueError):
            runner.confirm_repair(rows, log + log, ordinal=2)

    def test_pool_rejects_different_workloads_and_duplicated_order(self):
        def order(policies):
            return [dict(policy=p, seconds=8, work="scroll") for p in policies]
        a, b = order("ABBA"), order("BAAB")
        check_matched(a, b)
        for other in [a, b[:3], [*b[:3], dict(b[3], seconds=7)],
                      [*b[:3], dict(b[3], work="movement")], [*b[:3], dict(b[3], tagged={})]]:
            with self.assertRaises(ValueError):
                check_matched(a, other)

    def test_resource_units_and_missing_measurements(self):
        with TemporaryDirectory() as d:
            run = Path(d)
            (run / "topology.log").write_text("active at (-720, 0), 1280x720 at 60 Hz, mirror=no")
            (run / "host.log").write_text(
                "macOS sender settings interval_percent=90 send_queue_capacity=1\n"
                "gop_trial configured target_bps=6000000 window_ms=0 peak_percent=0\n"
                "host network cpu_one_core_millipercent=22210 resident_bytes=2097152 rtt_ms=9.18\n"
                "remote receiver statistics resident_bytes: Some(4194304)\n"
                "host pulled encoded frame frame_id=1000000 pulled_ns=4010000 encode_us=3000\n"
                "host wrote media frame frame_id=1000000 capture_to_write_start_us=3810\n"
                "host slow cursor tick timer_late_us=9000 location_us=17\n")
            self.assertEqual(settings(run), ("1280x720 at 60 Hz, mirror=no", 90, 1, 6000000))
            result = resources(run)
            self.assertEqual(result["host_one_core_pct"]["first"], 22.21)
            self.assertEqual(result["host_mib"]["first"], 2)
            self.assertEqual(result["receiver_mib"]["last"], 4)
            self.assertEqual(result["capture_to_pull_less_encode_us"]["last"], 10)
            self.assertEqual(result["pull_to_write_start_us"]["first"], 800)
            self.assertEqual(result["slow_timer_late_us"]["first"], 9000)
            self.assertNotIn("system_gpu_pct", result)

    def test_existing_session_is_rejected_before_receiver_activation(self):
        def populate(_size, ids, count):
            ids[0] = 7
            count._obj.value = 1
            return 0
        with patch.object(runner.ctypes, "CDLL") as load:
            cg = load.return_value
            cg.CGGetOnlineDisplayList.side_effect = populate
            cg.CGDisplayVendorNumber.return_value = 0xF405
            cg.CGDisplayModelNumber.return_value = 1
            with self.assertRaisesRegex(RuntimeError, "already online"):
                runner.online(require_idle=True)
            self.assertEqual(runner.online(), {7})
            cg.CGDisplayModelNumber.return_value = 2
            self.assertEqual(runner.online(require_idle=True), {7})

    def test_demand_requires_confirmed_prepared_session_and_feedback(self):
        line = ("capturing desktop display decoder_feedback=true\n"
                "macOS sender settings initial_encoder=EncoderSettings { real_time: Some(false), "
                "reordering: Some(false), sync_frames: Some(18000), sync_seconds: Some(0) }\n")
        self.assertTrue(runner.demand_prepared(line))
        self.assertTrue(runner.demand_prepared("vt_schedule realtime=0 verified=1 automatic=1 demand=1"))
        for bad in (line + line, line.replace("true", "false"), line.replace("18000", "60"),
                    line.replace("Some(0)", "None"), line.replace("false", "true")):
            self.assertFalse(runner.demand_prepared(bad))

    def test_seam_checks_use_logical_desktop_points_and_partial_overlap(self):
        host = (0, 0, 1512, 982)
        # 2732 x 2048 backing pixels at 2x. Pair order is host, extension.
        for rect, side, sample in [
                ((-1366, -119, 1366, 1024), "left", ((0.5, 452.5), (-0.5, 452.5))),
                ((1512, 105, 1366, 1024), "right", ((1511.5, 543.5), (1512.5, 543.5))),
                ((170, -1024, 1366, 1024), "above", ((841., 0.5), (841., -0.5))),
                ((-150, 982, 1366, 1024), "below", ((608., 981.5), (608., 982.5)))]:
            edge, pairs = runner.seam_samples(host, rect)
            self.assertEqual((edge, pairs[1]), (side, sample))
            self.assertEqual(len(pairs), 3)
        for x, y in [(1511, 0), (1513, 0), (1512, 982)]:
            with self.assertRaises(ValueError):
                runner.seam_samples(host, (x, y, 1366, 1024))

    def test_placement_requires_all_edges_restored_position_and_subsequent_output(self):
        receiver = "remote receiver statistics remote=ReceiverStatistics { presented_millifps: 59000 }"
        moved = "placement trial moved x=0 y=100\n" * 4
        end = "placement trial complete x=1512 y=-91 notified=true\n"
        start = "placement trial restored x=1512 y=-91 changed=true\n"
        first = runner.verify_placement(moved + end + receiver)
        self.assertEqual(runner.verify_placement(start + receiver, first), ("1512", "-91"))
        for log in (end+receiver, moved+end, moved+end+receiver+"placement trial failed",
                    moved+end.replace("true", "false")+receiver):
            with self.assertRaises(ValueError):
                runner.verify_placement(log)
        with self.assertRaises(ValueError):
            runner.verify_placement(start+receiver, ("1512", "0"))
        with self.assertRaises(ValueError):
            runner.verify_placement(start.replace("true", "false")+receiver+" changed=true", first)

    def test_lease_must_be_new_and_exact(self):
        match = runner.NEGOTIATION.search(
            "capturing desktop display display_id=32 kind=Extend width: 1920, height: 1080, "
            "refresh_millihertz: 60000 separate_cursor=true")
        self.assertEqual(runner.verify_display(match, {1}, {1, 32}, 1080), "32")
        for before, after, height in [({32}, {32}, 1080), ({1}, {32}, 1080),
                                      ({1}, {1, 32}, 720), ({1}, {1, 2, 32}, 1080)]:
            with self.assertRaises(RuntimeError):
                runner.verify_display(match, before, after, height)
        embedded = runner.NEGOTIATION.search(match.string.replace("true", "false"))
        with self.assertRaisesRegex(RuntimeError, "cursor"):
            runner.verify_display(embedded, {1}, {1, 32}, 1080)
        self.assertEqual(runner.verify_display(embedded, {1}, {1, 32}, 1080, False), "32")
        for change in (("Extend", "Mirror"), ("true", "unknown"), ("60000", "30000")):
            self.assertIsNone(runner.NEGOTIATION.search(match.string.replace(*change)))

    def test_untraced_rejects_overrides_and_isolates_environment(self):
        base = dict(untraced=True, already_open=False, credit_kib=512, gop=1)
        switches = ("tags", "trace_writer", "order", "filler", "demand", "receipts",
                    "offline", "sparse", "fresh_drawables", "interval", "geometry_clock",
                    "document_clock", "probe_idle_loss", "probe_reference_loss", "probe_decoder_restart", "probe_receiver_hold", "probe_slow_trace")
        base.update(dict.fromkeys(switches, False))
        runner.check_untraced(Namespace(**base))
        self.assertEqual(runner.sender_environment(Namespace(**base), Path("unused")), {})
        for opts in [dict(credit_kib=1024), dict(gop=2), dict(untraced=False, already_open=True),
                     *[{switch: True} for switch in switches]]:
            with self.assertRaises(ValueError):
                runner.check_untraced(Namespace(**(base | opts)))
        with patch.dict(runner.os.environ, {"PATH": "/bin", "RUST_LOG": "trace",
                                           "LOCAL_DISPLAY_INDEPENDENT_CURSOR": "1",
                                           "DEVICECTL_CHILD_LOCAL_DISPLAY_TRIAL_FULL_CREDIT": "1"},
                        clear=True):
            self.assertEqual(runner.ordinary_environment(), {"PATH": "/bin"})

    def test_receiver_pid_matches_exact_executable_and_handles_missing_tools(self):
        row = '{"processIdentifier":27,"executable":"file:///A/Local%20Display.app/Local%20Display"}'
        args = Namespace()
        with patch.object(runner, "device_cmd") as query:
            for rows, expected in ((row, 27), (row.replace("A/Local", "A/Other"), None),
                                   ("", None), (f"{row},{row}", None)):
                query.return_value = '{"result":{"runningProcesses":[' + rows + ']}}'
                self.assertEqual(runner.mobile_pid(args), expected)
            query.side_effect = RuntimeError("unavailable")
            self.assertIsNone(runner.mobile_pid(args))

    def test_untraced_validates_both_rss_clocks_and_refuses_frame_traces(self):
        with TemporaryDirectory() as d:
            run = Path(d)
            schedule = run / "schedule"
            schedule.write_text("block 0 scroll 10 30 10.01\nfinished 30.01\n")
            log = ("capturing desktop display display_id=32 kind=Extend width: 2560, height: 1440, "
                   "refresh_millihertz: 60000 separate_cursor=false\n"
                   "macOS sender settings interval_percent=90 send_queue_capacity=2\n")
            for elapsed in (5, 10, 15, 20):
                log += ("host network resident_bytes=4194304\n"
                        f"remote receiver statistics elapsed_secs: {elapsed}, "
                        "presented_millifps: 59133, hardware_decoder: Some(true), "
                        "resident_bytes: Some(1048576)\n")
            host = run / "host.log"
            host.write_text(log)
            summary = runner.untraced_summary(run, schedule)
            self.assertEqual(summary["resources"]["receiver_mib"]["n"], 4)
            self.assertEqual(summary["send_queue_capacity"], 2)
            self.assertIsNone(summary["host_locked_samples"])
            (run / "environment").write_text("console_lock=yes\nconsole_lock=unknown\n")
            self.assertEqual(runner.untraced_summary(run, schedule)["host_locked_samples"], 1)
            candidate = log.replace("separate_cursor=false", "separate_cursor=true decoder_feedback=true")
            candidate += ("initial_encoder=real_time: Some(false) reordering: Some(false) "
                          "sync_frames: Some(18000) sync_seconds: Some(0)\n")
            host.write_text(candidate)
            self.assertTrue(runner.untraced_summary(run, schedule, True)["recovery"])
            with self.assertRaises(ValueError):
                runner.untraced_summary(run, schedule)
            for bad in (log, candidate.replace("18000", "60"), candidate.replace("feedback=true", "feedback=false"),
                        candidate + "host decoder receipt frame_id=2\n"):
                host.write_text(bad)
                with self.assertRaises(ValueError):
                    runner.untraced_summary(run, schedule, True)
            for bad in (log.replace("Some(1048576)", "None"), log.replace("elapsed_secs: 20", "elapsed_secs: 5"),
                        log.replace("resident_bytes=4194304", ""), log.replace("59133", "0"),
                        log + "host wrote media frame frame_id=1\n", log + "trial_trace writer=worker\n"):
                host.write_text(bad)
                with self.assertRaises(ValueError):
                    runner.untraced_summary(run, schedule)

    def test_schedule_fits_trace_capacity(self):
        blocks = runner.schedule(Namespace(order=None, work="endurance"))
        self.assertEqual(sum(t for _, t in blocks), 1800)
        self.assertEqual(blocks[0][0], "static")
        self.assertEqual(runner.schedule(Namespace(order="BAAB", work="tags", seconds=12)),
                         [("tags", 55)])

    def test_burst_must_match_the_actual_reader(self):
        frames = [SimpleNamespace(capture=i, size=361000 if i == 30 else 1000) for i in range(60)]
        lines = [f"filler trial frame_id={i} block=0 slot={i} burst=true added={360000 if i == 30 else 0}"
                 for i in range(60)]
        self.assertEqual(probes(lines, frames), {30: "burst"})
        for damaged in (lines[1:], lines[:-1], [*lines, lines[0]],
                        [s.replace("360000", "6000") for s in lines]):
            with self.assertRaises(ValueError):
                probes(damaged, frames)
        frames[30].size = 1000
        with self.assertRaises(ValueError):
            probes(lines, frames)

    def test_burst_superseded_before_presentation_is_still_inside_gap(self):
        frames = [SimpleNamespace(times=t) for t in (
            {"presented_us": 1}, {"replaced_us": 76256}, {"presented_us": 83334})]
        self.assertEqual(list(span_gaps(frames)), [(1, 2, 83.333)])
        frames[1].times.clear()
        with self.assertRaises(ValueError):
            list(span_gaps(frames))
