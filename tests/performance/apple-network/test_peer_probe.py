from contextlib import redirect_stdout
from io import StringIO
import unittest

from peer_probe import verify_arms
from peer_report import arm, cadence


class PeerTimingTests(unittest.TestCase):
    def test_duplicate_or_older_heartbeat_cannot_end_a_hold(self):
        self.assertEqual(cadence([(200, 2), (0, 1), (8_000_000, 2), (42_000_000, 1),
                                  (90_000_200, 4), (99_000_000, 3)]),
                         (3, "0.00/90.00/90.00/90.00", 1))

    def test_both_authenticated_paths_must_finish(self):
        tx = "LD_TX_AUTH a\nLD_SENT a\n"
        rx = "LD_RX_AUTH a\nLD_DONE a\n"
        verify_arms(tx, rx, False)
        with self.assertRaises(ValueError):
            verify_arms(tx, rx, True)
        verify_arms(tx + "B_LD_TX_AUTH b\nB_LD_SENT b\n",
                    rx + "B_LD_RX_AUTH b\nB_LD_DONE b\n", True)
        with self.assertRaises(ValueError):
            verify_arms("B_LD_TX_AUTH b\nB_LD_SENT b\n", rx, False)

    def test_partial_unit_counts_as_heartbeat_only(self):
        # Unrelated monotonic epochs. Local echo RTT uses the sender clock.
        tx = ("LD_SENT 3 40 1 0 40 500000000000\n"
              "LD_TX 1 500000000000 500008000000 10\nLD_TX 3 500033333333 0 0\n")
        rx = "LD_READ 1 10 30 40\nLD_READ 3 33333343 33333343 1\nLD_DONE 43\n"
        summary = StringIO()
        with redirect_stdout(summary):
            result = arm(tx, rx, "")
        self.assertEqual(result, (500000000000, 3, [(10, 1), (33333343, 3)]))
        self.assertIn("units 1 / 3", summary.getvalue())
        self.assertIn("missing packets 39 echoes 1 RTT 8.00/", summary.getvalue())
        with self.assertRaises(ValueError):
            arm(tx, rx.replace(" 10 30 ", " 11 30 "), "")
        with self.assertRaises(ValueError):
            arm(tx, rx + "LD_READ 3 33333343 33333343 1\n", "")
