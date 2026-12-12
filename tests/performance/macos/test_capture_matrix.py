import unittest

from capture_matrix import (live_summary, parse_capture, parse_producer, parse_submissions,
                            parse_tags, summarize)
from gop_trial import Frame


def source():
    return parse_producer([
        line for n in range(1, 8)
        for line in [f'submit {n} {n} {n}.002 {n}.003 0 0', f'gpu {n} {n}.003 {n}.004 4',
                     f'shown {n} 0 {n}.02']
    ])


class CaptureAnalysis(unittest.TestCase):
    def test_live_floor_omits_delivery_and_ignores_receiver_clock_offset(self):
        # Three distinct samples, but only two source images.
        ids = [1_010_000_000, 1_510_000_000, 2_010_000_000]
        tags = {fid: (n, 0, 0) for fid, n in zip(ids, (1, 1, 2))}
        pulled = {fid: (False, 4000, 0) for fid in ids}
        written = {fid: (fid // 1000 + 8000, 3000) for fid in ids}
        frames = []
        for seq, fid in enumerate(ids, 1):
            t = 8_000_000_000 + seq * 20_000
            frames.append(Frame(seq, fid, False, 10, 0, {
                'decode_start_us': t, 'decoded_us': t + 1000,
                'offered_us': t + 2000, 'presented_us': t + 6000}))

        def report():
            return live_summary(source(), tags, frames, pulled, written, 10**9, 3 * 10**9)

        row = report()
        self.assertEqual(row['tick_to_present_floor_p50_ms'], 21)
        self.assertEqual(row['unique_presented_fps'], 1)
        self.assertEqual(row['repeated'], 1)
        self.assertEqual(row['unique_present_gap_p50_ms'], 40)
        tags.pop(ids[0])
        with self.assertRaisesRegex(ValueError, 'tag'):
            report()
        frames.pop()
        with self.assertRaisesRegex(ValueError, 'unmatched writes'):
            report()

    def test_does_not_count_repeated_or_unknown_content(self):
        span, = parse_capture([
            'span baseline 1 3 0',
            'sample 1.01 1.02 1.02 1.011 1.012 7 1 0',
            'sample 1.51 1.5 1.5 1.511 1.512 8 1 0',
            'sample 2.01 2 2 2.011 2.012 7 0 0',
            'phase=baseline complete=3 omitted=0',
            'capture display_removed=2 status=0',
        ])
        row = summarize(source(), span)
        self.assertEqual(row['untagged'], 1)
        self.assertEqual(row['repeats'], 1)
        self.assertEqual(row['unique_capture_fps'], .5)
        self.assertEqual(row['mac_present_times'], 0)
        self.assertEqual(row['callback_minus_pts_p50_ms'], 10)
        self.assertEqual(row['surfaces'], 2)

    def test_no_display_leak_or_partial_data_allowed(self):
        with self.assertRaises(ValueError):
            parse_capture(['span source 1 2 0', 'capture display_removed=1 status=3'])
        with self.assertRaises(ValueError):
            parse_capture(['encode_span encode 1 2 1', 'capture display_removed=1 status=0'])
        with self.assertRaises(ValueError):
            summarize(source(), ('baseline', 1, 2, [(1.2, 1, 1, 1.21, 1.22, 1, 2, 0)]))

    def test_incomplete_or_duplicated_instrumentation(self):
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            parse_tags(['tag 1 2 3 4'] * 2)
        with self.assertRaisesRegex(ValueError, 'incomplete capture'):
            parse_capture(['span baseline 1 3 0', 'phase=baseline complete=7 omitted=0',
                           'capture display_removed=2 status=0'])
        events = source()
        del events['gpu'][2]
        with self.assertRaisesRegex(ValueError, 'GPU'):
            summarize(events, ('source', 1, 3, []))

    def test_tick_does_not_count_as_submission(self):
        events = source()
        events['submit'][2][2] = 3.001
        result = summarize(events, ('source', 1, 3, []))
        self.assertEqual(result['tick_fps'], 1)
        self.assertEqual(result['source_fps'], .5)

    def test_encoder_timing_without_equating_output_to_callback_rate(self):
        span, = parse_capture(['encoded 2010000000 2000000000 4300000 4200 0',
                               'encode_span encode 2000000000 3000000000 1',
                               'capture display_removed=1 status=0'])
        result = summarize(source(), span, parse_tags(['tag 2010000000 2 1000 2000']))
        self.assertEqual(result['vt_p99_ms'], 4.3)
        self.assertEqual(result['tag_tick_to_callback_p95_ms'], 10)
        self.assertIsNone(result['complete_fps'])
        self.assertIsNone(summarize(source(), span)['unique_capture_fps'])

    def test_separates_encoder_admission_call_and_completion(self):
        span = ('encode-short-depth5', 2, 3, [(2010000000, 2000000000, 4300000, 4200, 0)])
        tags = parse_tags(['tag 2010000000 2 1000 2000', 'tag 2020000000 2 1000 2000'])
        calls = parse_submissions(['submit_vt 2010000000 2013000000 2 2011000000'])
        row = summarize(source(), span, tags, calls)
        self.assertEqual(row['pre_admission_fps'], 2)
        self.assertEqual(row['encoded_fps'], 1)
        self.assertEqual(row['reserved_before_submit_max'], 2)
        self.assertEqual(row['vt_call_p50_ms'], 2)
        self.assertEqual(row['capture_to_vt_p50_ms'], 1)
        self.assertEqual(row['vt_p50_ms'], 4.3)
        with self.assertRaisesRegex(ValueError, 'missing VT'):
            summarize(source(), span, tags, {})
        with self.assertRaisesRegex(ValueError, 'invalid VT'):
            parse_submissions(['submit_vt 2010000000 2013000000 2 2015000000'])
