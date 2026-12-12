import unittest

from recovery_replay import Frame, Slot, draw_slots, replay, score


def frame(i, offered, acquired=None):
    # A 60 Hz source with unrelated host and receiver clock epochs.
    times = dict(decoded_us=offered - 1, offered_us=offered, draw_start_us=offered,
                 acquired_us=acquired or offered, submit_us=(acquired or offered) + 1,
                 presented_us=(acquired or offered) + 5000)
    return Frame(i + 1, 50_000_000_000 + i * 16_667_000, i == 0, 5000, 0, times)


class ReplayTests(unittest.TestCase):
    def test_relative_age_and_reset(self):
        frames = [frame(0, 2000), frame(1, 18_667), frame(2, 85_334, 85_434),
                  frame(3, 90_334), frame(4, 2_500_000)]
        self.assertEqual([s.excess_us for s in draw_slots(frames)], [0, 0, 50_100, 38_333, 0])
        quiet = draw_slots([frame(0, 2000), frame(40, 900_000)])
        self.assertEqual(quiet[-1].excess_us, 0)

    def test_latest_already_offered_only_and_no_double_submission(self):
        frames = [frame(0, 2000), frame(1, 78_667, 85_000), frame(2, 80_000),
                  frame(3, 83_000), frame(4, 85_000), frame(5, 101_667)]
        for f in frames[2:4]:
            f.times.update(replaced_us=frames[f.sequence].times["offered_us"])
            for k in ("acquired_us", "submit_us", "presented_us", "draw_start_us"):
                del f.times[k]
        frames[4].times["draw_start_us"] = frames[4].times["acquired_us"] = 85_002
        frames[4].times.update(submit_us=85_003, presented_us=91_000)
        slots = draw_slots(frames)
        self.assertEqual(slots[1].newest, 3)  # Exclude the exact tie.
        self.assertEqual([i for _, i in replay(slots, "latch", 50_000)], [0, 3, 4, 5])
        self.assertEqual([i for _, i in replay(slots, "latch", 70_000)], [0, 1, 4, 5])

    def test_static_last_frame_survives_even_when_late(self):
        frames = [frame(0, 2000), frame(1, 90_000, 100_000), frame(2, 95_000),
                  frame(3, 200_000)]
        frames[2].times.update(draw_start_us=100_002, acquired_us=100_003, submit_us=100_004,
                               presented_us=110_000)
        slots = draw_slots(frames)
        self.assertEqual([i for _, i in replay(slots, "latch", 50_000)], [0, 2, None, 3])
        self.assertEqual([i for _, i in replay(slots, "suppress", 50_000)], [0, None, 2, 3])

    def test_failed_drawable_cannot_count_as_a_win(self):
        frames = [frame(i, 2000 + 16_667 * i) for i in range(5)]
        slots = [Slot(0, 0, 0, 1000), Slot(1, 1, 0, 20_000),
                 Slot(2, 3, 70_000, None), Slot(3, 3, 0, 90_000)]
        choices = list(replay(slots, "latch", 50_000))
        self.assertEqual([i for _, i in choices], [0, 1, 3, None])
        stats = score(frames, choices, [("motion", frames[0].capture, frames[4].capture)])
        self.assertEqual(stats["terminal_losses"], 1)
        self.assertEqual(stats["shown"], 2)
        self.assertEqual(stats["submitted"], 3)

    def test_suppression_and_early_consumption_can_extend_holds(self):
        frames = [frame(i, 2000 + 16_667 * i) for i in range(5)]
        slots = [Slot(0, 0, 0, 1000), Slot(1, 2, 50_000, 50_000),
                 Slot(2, 2, 0, 95_000), Slot(3, 3, 0, 130_000)]
        block = [("motion", frames[0].capture, frames[4].capture)]
        baseline, suppress, latch = [score(frames, replay(slots, p, 50_000), block)
                                     for p in ("observed", "suppress", "latch")]
        self.assertEqual(baseline["holds"], [])
        self.assertEqual(suppress["holds"][0][0], 94)
        self.assertEqual(latch["holds"][0][0], 80)
        self.assertAlmostEqual(suppress["gain_ms"], -16.667 * 45 / 129)
        self.assertAlmostEqual(latch["gain_ms"], 16.667 * 45 / 129)
        self.assertEqual(latch["terminal_losses"], 0)

    def test_reject_incomplete_or_inconsistent_traces(self):
        frames = [frame(0, 2000), frame(1, 18_667)]
        with self.assertRaises(ValueError):
            draw_slots(frames[::-1])
        with self.assertRaises(ValueError):
            score(frames, replay(draw_slots(frames), "observed", 0),
                  [("motion", 0, frames[-1].capture)])
        del frames[1].times["presented_us"]
        with self.assertRaises(ValueError):
            draw_slots(frames)


if __name__ == "__main__":
    unittest.main()
