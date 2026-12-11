import contextlib
import io
from pathlib import Path
import tempfile
import unittest

import gop_trial as trial


class GOPTrialTests(unittest.TestCase):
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
