import unittest

from capture_matrix import (live_summary, parse_capture, parse_producer, parse_submissions,
                            parse_tags, summarize, source_phase, phase_response)
from gop_trial import Frame
from trial_summary import MotionPool


def source():
    return parse_producer([
        line for n in range(1, 8)
        for line in [f'submit {n} {n} {n}.002 {n}.003 0 0', f'gpu {n} {n}.003 {n}.004 4',
                     f'shown {n} 0 {n}.02']
    ])


class CaptureAnalysis(unittest.TestCase):
    def test_phase_intervention_checks_actual_call_and_coverage(self):
        events = dict(submit={}, gpu={}, shown={}, miss={280: [], 281: [], 670: []})
        samples = []
        for i in range(282, 861):
            if i in events['miss']:
                continue
            t = i / 60
            extra = 1 / 60 if 440 <= i < 670 else 0
            events['submit'][i] = [t, t, t + (.017 if i == 440 else .001), t, t + 1/60]
            events['gpu'][i] = [t, t + .002, 4]
            events['shown'][i] = [0, t + .018 + extra]
            samples.append((t + .021 + extra, 0, 0, 0, 0, 0, i))
        row = phase_response(events, samples, 'phase-recover')
        self.assertEqual([row[w + '_late'] for w in ('before', 'during', 'after')], [0, 190, 0])
        alone = phase_response(events, None, 'phase-recover')
        self.assertEqual([alone[w + '_handler_late'] for w in ('before', 'during', 'after')],
                         [0, 190, 0])
        self.assertEqual(alone['during_source_gpu_late'], 0)
        self.assertNotIn('after_age_p50_ms', alone)
        shown = events['shown'].pop(465)
        with self.assertRaisesRegex(ValueError, "coverage"):
            phase_response(events, None, 'phase-recover')
        events['shown'][465] = shown
        self.assertLess(row['gpu_minus_target_ms'], 0)
        self.assertGreater(row['call_minus_target_ms'], 0)
        with self.assertRaisesRegex(ValueError, 'incomplete'):
            phase_response(events, samples[:-40], 'phase-recover')
        with self.assertRaisesRegex(ValueError, 'missing'):
            phase_response(events, samples, 'phase-delayed')
        events['submit'][440][2] = events['submit'][440][0]
        with self.assertRaisesRegex(ValueError, 'target'):
            phase_response(events, samples, 'phase-recover')

    def test_phase_counts_runs_in_display_order_not_repeated_callbacks(self):
        events = source()
        for n in range(1, 8):
            events["submit"][n][3:] = [n, n+.016]
            events["shown"][n][1] = n + (.034 if n in (2, 3, 6) else .017)
        rows = [(1,1.020), (2,2.037), (2,2.038), (3,3.037), (4,4.020), (6,6.037)]
        result = source_phase(events,rows)
        self.assertEqual([result[k] for k in ("matched","late","runs","longest","first_late","both_late","gpu_late")],
                         [5,3,2,2,2,3,0])
        self.assertEqual(result["late_residual_p50_ms"],3)
        with self.assertRaisesRegex(ValueError,"order"):
            source_phase(events, reversed(rows))

    def test_tagged_pool_resets_tag_identity_and_checks_coverage(self):
        pool = MotionPool()
        for clock in (3_000_000_000, 8_000_000_000):
            ids = [1_010_000_000, 1_510_000_000, 2_010_000_000]
            tags = dict(zip(ids, [(1,), (1,), (2,)]))
            pulled = {fid: (False, 4000, 0) for fid in ids}
            written = {fid: (fid // 1000 + 8000, 3000) for fid in ids}
            frames = []
            for seq, fid in enumerate(ids, 1):
                t = clock + seq * 20_000
                frames.append(Frame(seq, fid, False, 10, 0, {
                    'decode_start_us': t, 'decoded_us': t + 1000,
                    'offered_us': t + 2000, 'presented_us': t + 6000,
                    'gpu_start_us': t + 3000, 'gpu_end_us': t + 4000}))
            pool.add(frames, pulled, written, 2)
            events = source()
            for n in (1, 2):
                events['submit'][n][3:] = [n, n + .016]
            row = live_summary(events, tags, frames, pulled, written, 10**9, 3 * 10**9,
                               samples=pool.tagged)
            self.assertEqual(row['target_samples'], 3)
            self.assertEqual(row['capture_next_refresh'], 1)
            self.assertEqual(row['handler_next_refresh'], 0)
            self.assertEqual(row['both_next_refresh'], 0)
            pool.unique += row['unique_presented']
        result = pool.report()
        self.assertEqual(result['unique_presented_fps'], 1)
        self.assertEqual(result['repeated'], 2)
        self.assertEqual(result['tagged']['unique_present_gap']['n'], 2)
        self.assertEqual(result['tagged']['acquire']['n'], 0)
        self.assertEqual(result['tagged']['gpu_end_to_present']['ms'], '2.00/2.00/2.00/2.00')
        self.assertEqual(result['tagged']['source_gpu_end_to_capture']['ms'], '6.00/506.00/506.00/506.00')
        self.assertEqual(result['tagged']['target_to_source_handler']['ms'], '4.00/4.00/4.00/4.00')
        self.assertEqual(result['tagged']['earlier_handler_tick_to_capture']['n'], 4)
        self.assertNotIn('delayed_handler_tick_to_capture', result['tagged'])
        self.assertEqual(result['tagged']['source_handler_to_capture']['ms'], '-10.00/490.00/490.00/490.00')
        pool.add(frames, pulled, written, 2)
        with self.assertRaisesRegex(ValueError, 'coverage'):
            pool.report()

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
        self.assertEqual(row['target_samples'], 0)
        self.assertIsNone(row['gpu_late'])
        self.assertEqual(row['tick_to_present_floor_p50_ms'], 21)
        self.assertNotIn('tick_to_present_ceiling_p50_ms', row)
        ack = {fid: fid + 13_000_000 for fid in ids}
        paired = live_summary(source(), tags, frames, pulled, written, 10**9, 3 * 10**9, receipts=ack)
        self.assertEqual(paired['tick_to_present_ceiling_p50_ms'], 28)
        events = source()
        # Classify on the app's completion notification. ID 1 has a second,
        # much later draw which must not contribute. ID 2 misses GPU target.
        events['submit'][1][3:] = [1, 1.009]
        events['submit'][2][3:] = [2, 2.0035]
        samples = {}
        live_summary(events, tags, frames, pulled, written, 10**9, 3 * 10**9,
                     samples=samples, receipts=ack)
        self.assertEqual(samples['delayed_handler_tick_to_capture'], [10])
        self.assertAlmostEqual(samples['delayed_handler_acquire'][0], 2)
        self.assertAlmostEqual(samples['delayed_handler_gpu_margin'][0], 5)
        self.assertAlmostEqual(samples['delayed_handler_handler_to_capture'][0], -10)
        self.assertEqual(samples['delayed_handler_post_capture_floor'], [11])
        self.assertEqual(samples['delayed_handler_tick_ceiling'], [28])
        self.assertNotIn('earlier_handler_tick_floor', samples)
        ack.pop(ids[0])
        with self.assertRaisesRegex(ValueError, 'receipt'):
            live_summary(source(), tags, frames, pulled, written, 10**9, 3 * 10**9, receipts=ack)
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
