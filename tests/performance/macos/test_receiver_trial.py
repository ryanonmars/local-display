import unittest
from argparse import Namespace
from types import SimpleNamespace

import receiver_trial as runner
from trial_summary import probes, span_gaps


class ReceiverTrials(unittest.TestCase):
    def test_lease_must_be_new_and_exact(self):
        match = runner.NEGOTIATION.search(
            "capturing desktop display display_id=32 kind=Extend width: 1920, height: 1080, "
            "refresh_millihertz: 60000 separate_cursor=true")
        self.assertEqual(runner.verify_display(match, {1}, {1, 32}, 1080), "32")
        for before, after, height in [({32}, {32}, 1080), ({1}, {32}, 1080),
                                      ({1}, {1, 32}, 720), ({1}, {1, 2, 32}, 1080)]:
            with self.assertRaises(RuntimeError):
                runner.verify_display(match, before, after, height)
        for change in (("Extend", "Mirror"), ("true", "false"), ("60000", "30000")):
            self.assertIsNone(runner.NEGOTIATION.search(match.string.replace(*change)))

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
