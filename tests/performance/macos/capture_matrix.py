"""Join opt-in --bench-capture timings to the independent tagged Metal producer.

All times are on the Mac's host clock. A source submission or drawable callback
is not evidence of physical scanout. Only validated tags count as unique content.
"""
import argparse
import csv
import math
from pathlib import Path
import sys

from gop_trial import read_host, read_phone


def intervals(times):
    return [(b - a) * 1000 for a, b in zip(times, times[1:])]


def describe(row, key, values):
    values = sorted(values)
    for name, q in [('p50', .5), ('p95', .95), ('p99', .99), ('max', 1)]:
        row[f'{key}_{name}_ms'] = round(values[math.ceil(len(values) * q) - 1], 3) if values else None


def parse_producer(lines):
    events = {'submit': {}, 'gpu': {}, 'shown': {}, 'miss': {}}
    lengths = {'submit': 5, 'gpu': 3, 'shown': 2, 'miss': 1}
    for line in lines:
        kind, seq, *fields = line.split()
        ident = int(seq)
        if (kind not in events or len(fields) != lengths[kind] or not 1 <= ident <= 65535
                or ident in events[kind] or not all(math.isfinite(float(n)) for n in fields)):
            raise ValueError('invalid source record')
        events[kind][ident] = list(map(float, fields))
    return events


def parse_capture(lines):
    spans = []
    encoded = []
    removed = False
    pending = None
    for line in lines:
        if line.startswith('span '):
            _, phase, start, end, _ = line.split()
            if pending or not (0 < float(start) < float(end) < math.inf):
                raise ValueError('invalid arm bounds')
            spans.append((phase, float(start), float(end), []))
            pending = None if phase == 'source' else phase
        elif line.startswith('sample '):
            _, arrival, pts, display, ready, finish, surface, seq, idle = line.split()
            if not pending:
                raise ValueError('sample outside capture phase')
            spans[-1][-1].append((float(arrival), float(pts), float(display), float(ready),
                                  float(finish), int(surface), int(seq), int(idle)))
        elif line.startswith('phase='):
            summary = dict(field.split('=', 1) for field in line.split() if '=' in field)
            if (not pending or pending != summary.get('phase') or summary.get('omitted') != '0'
                    or len(spans[-1][-1]) != int(summary.get('complete', -1))):
                raise ValueError('incomplete capture arm')
            pending = None
        elif line.startswith('encoded '):
            _, fid, pts, latency, size, sync = line.split()
            encoded.append(tuple(map(int, (fid, pts, latency, size, sync))))
        elif line.startswith('encode_span '):
            _, phase, start, end, count, *counters = line.split()
            if (pending or int(count) != len(encoded) or not encoded
                    or not all(int(start) <= f[0] < int(end) for f in encoded)):
                raise ValueError('incomplete encoder arm')
            spans.append((phase, int(start)/1e9, int(end)/1e9, encoded))
            encoded = []
        elif line.startswith('capture display_removed='):
            removed = line.strip().endswith(' status=0')
    if not spans or not removed or encoded or pending:
        raise ValueError('missing arms or unverified display removal')
    return spans


def parse_tags(lines):
    tags = {}
    for line in lines:
        if line.startswith('tag '):
            _, frame, ident, ready, probe = line.split()
            if int(frame) in tags:
                raise ValueError('duplicate frame identifier')
            tags[int(frame)] = (int(ident), int(ready), int(probe))
    return tags


def parse_submissions(lines):
    calls = {}
    for line in lines:
        if line.startswith('submit_vt '):
            _, fid, after, busy, *before = line.split()
            # An earlier trace schema recorded only the return timestamp.
            start = int(before[0]) if before else None
            if (int(fid) in calls or len(before) > 1 or int(busy) < 0
                    or start is not None and not int(fid) <= start <= int(after)):
                raise ValueError('invalid VT submission record')
            calls[int(fid)] = (start, int(after), int(busy))
    return calls


def producer_summary(events, label, start, end):
    duration = end - start
    if duration <= 0:
        raise ValueError('non-positive trial window')
    submitted = events['submit']
    if not submitted or min(x[0] for x in submitted.values()) > start or max(x[0] for x in submitted.values()) < end - .25:
        raise ValueError('source does not cover arm')
    selected = [(n, v) for n, v in submitted.items() if start <= v[0] < end]
    tick = [v[0] for _, v in selected]
    committed = [v[2] for v in submitted.values() if start <= v[2] < end]
    # Attribute completions by source tick, not callback scheduling time.
    gpu = [events['gpu'][n] for n, _ in selected if n in events['gpu']]
    if not tick or len(gpu) != len(tick) or any(v[2] != 4 for v in gpu):
        raise ValueError('missing producer updates or GPU error')
    row = dict(phase=label, tick_fps=round(len(tick) / duration, 2),
               source_fps=round(len(committed) / duration, 2),
               source_gaps_50=sum(g >= 50 for g in intervals(committed)),
               no_drawable=sum(start <= v[0] < end for v in events['miss'].values()),
               mac_present_times=sum(events['shown'].get(n, [0])[0] > 0 for n, _ in selected))
    describe(row, 'tick_gap', intervals(tick))
    describe(row, 'commit_gap', intervals(committed))
    describe(row, 'next_drawable', [(v[1]-v[0])*1000 for _, v in selected])
    describe(row, 'producer_gpu', [(v[1]-v[0])*1000 for v in gpu])
    return row


def summarize(events, span, encoded_tags=None, submissions=None):
    label, start, end, samples = span
    duration = end - start
    submitted = events['submit']
    row = producer_summary(events, label, start, end)
    encode = label in ('encode', 'encode-short', 'encode-short-depth5')
    row['encoded_fps'] = round(len(samples)/duration, 2) if encode else None
    describe(row, 'vt', [s[2]*1e-6 for s in samples] if encode else [])
    calls = []
    if encode and submissions is not None:
        for fid, *_ in samples:
            if fid not in submissions:
                raise ValueError('missing VT submission')
            calls.append((fid, *submissions[fid]))
    if encode and encoded_tags:
        row['pre_admission_fps'] = round(sum(start <= f / 1e9 < end for f in encoded_tags) / duration, 2)
    else:
        row['pre_admission_fps'] = None
    row['reserved_before_submit_max'] = max((r[3] for r in calls), default=None)
    describe(row, 'vt_call', [(a-b)/1e6 for _, b, a, _ in calls if b is not None])
    describe(row, 'capture_to_vt', [(b-f)/1e6 for f, b, _, _ in calls if b is not None])
    if encode:
        # These are the captures surviving admission, not all SC callbacks.
        output = []
        for frame, pts, _, _, _ in samples:
            ident, _, probe = (encoded_tags or {}).get(frame, (0, 0, 0))
            output.append((frame/1e9, pts/1e9, None, frame/1e9, (frame+probe)/1e9, 0, ident, 0))
        samples = output
    tags = {}
    for arrival, _, _, _, _, _, ident, _ in samples:
        if not ident:
            continue
        if ident not in submitted or submitted[ident][0] > arrival:
            raise ValueError('tag not attributable to producer')
        tags.setdefault(ident, arrival)
    if any(g <= 0 for g in intervals([s[0] for s in samples])):
        raise ValueError('non-increasing callback clock')
    if label != 'source' and not samples:
        raise ValueError('empty capture phase')
    row.update(callbacks=len(samples) if not encode else None,
               complete_fps=round(len(samples) / duration, 2) if not encode and label != 'source' else None,
               unique_capture_fps=round(len(tags) / duration, 2) if tags else None,
               untagged=sum(not s[6] for s in samples), repeats=sum(bool(s[6]) for s in samples) - len(tags),
               surfaces=len({s[5] for s in samples if s[5]}))
    describe(row, 'source_pts_gap', intervals([s[1] for s in samples]))
    describe(row, 'callback_gap', intervals([s[0] for s in samples]))
    describe(row, 'unique_gap', intervals(list(tags.values())))
    describe(row, 'tag_tick_to_callback', [(t-submitted[n][0])*1000 for n, t in tags.items()])
    describe(row, 'callback_minus_pts', [(s[0]-s[1])*1000 for s in samples])
    row.update({'phase_' + k: v for k, v in source_phase(events, tags.items()).items()})
    describe(row, 'readiness', [(s[3]-s[0])*1000 for s in samples] if not encode else [])
    describe(row, 'probe_cost', [(s[4]-s[3])*1000 for s in samples])
    return row


def source_phase(events, arrivals):
    """Track phase changes among first observations of each guarded ID.
    The virtual display frequently has no nonzero presentedTime. The handler
    records a notification, not a measurement of display scan-out.
    """
    seen = set()
    result = dict(matched=0, late=0, runs=0, longest=0, first_late=None,
                  both_late=0, gpu_late=0)
    residual = {False: [], True: []}
    current = 0
    previous = 0
    for tag, arrival in arrivals:
        if not tag or tag in seen:
            continue
        if tag < previous:
            raise ValueError("out-of-order source phase tags")
        seen.add(tag)
        previous = tag
        link = events['submit'].get(tag)
        gpu = events['gpu'].get(tag)
        handler = events['shown'].get(tag)
        if not link or not gpu or gpu[2] != 4 or not handler or not link[4] > link[3] > 0:
            current = 0
            continue
        target = link[4]
        following = target + target - link[3]
        late = arrival >= following
        result['matched'] += 1
        result['gpu_late'] += gpu[1] > target
        result['late'] += late
        result['both_late'] += late and handler[1] >= following
        if late and current == 0:
            result['runs'] += 1
            result['first_late'] = result['first_late'] or tag
        current = current + 1 if late else 0
        result['longest'] = max(result['longest'], current)
        residual[late].append((arrival - handler[1]) * 1000)
    for late, values in residual.items():
        describe(result, 'late_residual' if late else 'normal_residual', values)
    return result


def phase_response(events, samples, mode):
    """Compare stable windows on either side of one controlled presentation.

    The producer numbers attempted ticks, including the deliberate omissions.
    Use actual submit and GPU timestamps to verify the intervention.
    """
    missed = {280, 281}
    if mode == 'phase-recover':
        missed.add(670)
    if {i for i in events['miss'] if 280 <= i < 860} != missed:
        raise ValueError('unexpected missing source submission')
    tick = events['submit'][440]
    target = tick[4]
    row = dict(intervention=mode,
               call_minus_target_ms=round(1000 * (tick[2] - target), 3),
               gpu_minus_target_ms=round(1000 * (events['gpu'][440][1] - target), 3))
    if (tick[2] >= target) != (mode != 'phase-control'):
        raise ValueError('presentation intervention missed its target')
    arrivals = {}
    if samples is not None:
        for sample in samples:
            arrivals.setdefault(sample[6], sample[0])
    for name, lo, hi in [('before', 305, 430), ('during', 465, 655), ('after', 695, 860)]:
        # Independent of the capture stream. Measure the callback notification,
        # not presentedTime (often zero on a virtual monitor) or panel scanout.
        target_offsets = []
        acquire = []
        handler_late = gpu_late = 0
        for n in range(lo, hi):
            tick = events['submit'].get(n)
            gpu = events['gpu'].get(n)
            handler = events['shown'].get(n)
            if (not tick or not gpu or gpu[2] != 4 or not handler
                    or not tick[4] > tick[3] > 0 or handler[1] < tick[0]):
                raise ValueError('incomplete source notification coverage')
            target_offsets.append((handler[1] - tick[4]) * 1000)
            acquire.append((tick[1] - tick[0]) * 1000)
            handler_late += handler[1] >= 2 * tick[4] - tick[3]
            gpu_late += gpu[1] > tick[4]
        describe(row, name + '_handler_offset', target_offsets)
        describe(row, name + '_source_acquire', acquire)
        row[name + '_handler_late'] = handler_late
        row[name + '_source_gpu_late'] = gpu_late
        if samples is None:
            continue
        window = [(n, t) for n, t in arrivals.items() if lo <= n < hi]
        counts = source_phase(events, window)
        if counts['matched'] < (hi-lo) * .95 or counts['matched'] != len(window):
            raise ValueError('incomplete phase response')
        for key in ('matched', 'late', 'both_late', 'gpu_late'):
            row[f'{name}_{key}'] = counts[key]
        describe(row, name + '_age', [(t-events['submit'][n][0])*1000 for n,t in window])
    return row


def live_summary(events, tags, frames, pulled, written, start, end, *, samples=None, receipts=None):
    """Join the same source tags across a single uninterrupted physical run.

    A receiver can only begin decode after the host begins writing that frame.
    Sum disjoint *durations* on the two clocks. The resulting floor omits the
    intervening delay, including QUIC delivery. Never subtract device clocks.
    Optionally retain the raw per-stage durations to pool across windows.
    """
    selected = [f for f in frames if start <= f.capture < end]
    captures = [f.capture for f in selected]
    writes = sorted(fid for fid in written if start <= fid < end)
    if not selected or captures != writes or len(set(captures)) != len(captures):
        raise ValueError('unmatched writes or ambiguous input order')
    row = producer_summary(events, 'live', start / 1e9, end / 1e9)
    seconds = (end - start) / 1e9
    stages = {k: [] for k in ('encode', 'quic_write', 'decode', 'offer_to_present',
                              'tick_to_capture', 'commit_to_capture', 'tick_to_write_start',
                              'tick_to_present_floor', 'tick_to_source_gpu_end',
                              'source_gpu_end_to_capture', 'source_gpu_end_to_target',
                              'target_to_source_handler', 'target_to_capture',
                              'source_handler_to_capture', 'offer_to_draw', 'acquire',
                              'submit_to_gpu_start', 'receiver_gpu', 'gpu_end_to_present')}
    presentations = []
    phased = set()
    target_samples = late_capture = late_handler = both_late = missed_target = 0
    for f in selected:
        frame = f.capture
        tag = tags.get(frame, (0,))[0]
        source = events['submit'].get(tag)
        if not source or source[2] > frame / 1e9:
            raise ValueError('missing or invalid live tag')
        if not written.get(frame) or not pulled.get(frame) or pulled[frame][0] != f.keyframe:
            raise ValueError('unmatched encoder metadata')
        write_end, write_us = written[frame]
        tick_to_write = (write_end - write_us) / 1000 - source[0] * 1000
        stages['tick_to_write_start'].append(tick_to_write)
        stages['tick_to_capture'].append(frame / 1e6 - source[0] * 1000)
        stages['commit_to_capture'].append(frame / 1e6 - source[2] * 1000)
        stages['encode'].append(pulled[frame][1] / 1000)
        stages['quic_write'].append(write_us / 1000)
        t = f.times
        if 'decoded_us' in t:
            stages['decode'].append((t['decoded_us'] - t['decode_start_us']) / 1000)
        if 'presented_us' in t:
            if not (t['decode_start_us'] <= t['decoded_us'] <= t['offered_us'] <= t['presented_us']):
                raise ValueError('invalid receiver timing')
            group = None
            gpu = events['gpu'].get(tag)
            if gpu and gpu[2] == 4 and gpu[1] > 0:
                if not source[0] <= gpu[0] <= gpu[1] <= frame / 1e9:
                    raise ValueError('invalid source GPU timing')
                stages['tick_to_source_gpu_end'].append((gpu[1] - source[0]) * 1000)
                stages['source_gpu_end_to_capture'].append(frame / 1e6 - gpu[1] * 1000)
                # Signed offsets. A display-link target is a prediction and
                # the source's presented handler can run after capture. The
                # virtual drawable's presentedTime itself is often zero.
                target = source[4]
                if target > source[3] > 0:
                    stages['source_gpu_end_to_target'].append((target - gpu[1]) * 1000)
                    stages['target_to_capture'].append(frame / 1e6 - target * 1000)
                    if tag in events['shown']:
                        handler = events['shown'][tag][1]
                        stages['target_to_source_handler'].append((handler - target) * 1000)
                        stages['source_handler_to_capture'].append(frame / 1e6 - handler * 1000)
                        # Use the actual display-link interval for this tick.
                        following = target + (target - source[3])
                        # Classify using only the source's notification, never
                        # the capture or receive times we're comparing. Exclude
                        # GPU overruns and count just the first draw of each ID.
                        if gpu[1] <= target and tag not in phased:
                            group = 'delayed_handler' if handler >= following else 'earlier_handler'
                            phased.add(tag)
                        target_samples += 1
                        missed_target += gpu[1] > target
                        late_capture += frame / 1e9 >= following
                        late_handler += handler >= following
                        both_late += min(handler, frame / 1e9) >= following
            for name, a, b in (
                    ('offer_to_draw', 'offered_us', 'draw_start_us'),
                    ('acquire', 'acquire_start_us', 'acquired_us'),
                    ('submit_to_gpu_start', 'submit_us', 'gpu_start_us'),
                    ('receiver_gpu', 'gpu_start_us', 'gpu_end_us'),
                    ('gpu_end_to_present', 'gpu_end_us', 'presented_us')):
                if a in t and b in t:
                    if t[b] < t[a]:
                        raise ValueError(f'invalid {name} timing')
                    stages[name].append((t[b] - t[a]) / 1000)
            stages['offer_to_present'].append((t['presented_us'] - t['offered_us']) / 1000)
            lower = tick_to_write + (t['presented_us'] - t['decode_start_us']) / 1000
            stages['tick_to_present_floor'].append(lower)
            if group:
                capture = frame / 1e6 - source[0] * 1000
                for stage, duration in (
                        ('tick_to_target', (target - source[0]) * 1000),
                        ('acquire', (source[1] - source[0]) * 1000),
                        ('acquired_to_commit', (source[2] - source[1]) * 1000),
                        ('gpu_margin', (target - gpu[1]) * 1000),
                        ('target_to_handler', (handler - target) * 1000),
                        ('handler_to_capture', frame / 1e6 - handler * 1000),
                        ('tick_to_capture', capture),
                        ('post_capture_floor', lower - capture),
                        ('tick_floor', lower)):
                    stages.setdefault(group + '_' + stage, []).append(duration)
            if receipts:
                receipt = receipts.get(frame)
                if not receipt:
                    raise ValueError('missing source frame receipt')
                # Result sent after decode, before or after GPU execution.
                # The reverse path loosens this bound. No epoch alignment.
                upper = receipt/1e6 - source[0]*1000 + (t['presented_us'] - t['decoded_us']) / 1000
                if upper + 0.005 < lower:
                    raise ValueError('inconsistent source receipt bound')
                stages.setdefault('tick_to_present_ceiling', []).append(upper)
                if group:
                    stages.setdefault(group + '_tick_ceiling', []).append(upper)
            presentations.append((t['presented_us'], tag))
    unique = {}
    for stamp, tag in sorted(presentations):
        unique.setdefault(tag, stamp)
    if len(unique) < 2:
        raise ValueError('insufficient unique drawable presentations')
    stamps = list(unique.values())
    gaps = [(b - a) / 1000 for a, b in zip(stamps, stamps[1:])]
    row.update(inputs=len(selected), decoded=len(stages['decode']), presented=len(presentations),
               repeated=len(presentations) - len(unique), unique_presented=len(unique),
               unique_presented_fps=round(len(unique) / seconds, 2),
               target_samples=target_samples,
               gpu_late=missed_target if target_samples else None,
               capture_next_refresh=late_capture if target_samples else None,
               handler_next_refresh=late_handler if target_samples else None,
               both_next_refresh=both_late if target_samples else None,
               severe=sum(g >= 80 for g in gaps))
    row["source_phase"] = source_phase(events, ((tags[f.capture][0], f.capture / 1e9)
                                        for f in selected if 'presented_us' in f.times))
    stages['unique_present_gap'] = gaps
    for name, values in stages.items():
        describe(row, name, values)
        if samples is not None:
            samples.setdefault(name, []).extend(values)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--expect', help='expected ordered comma-separated arm names')
    parser.add_argument('--untagged', action='store_true', help='allow an explicit no-readback control')
    parser.add_argument('--live', action='store_true',
                        help='join source, host.log and phone.csv in a tagged physical trial, trimming 2s per edge')
    args = parser.parse_args()
    root = args.directory
    events = parse_producer((root / 'source').read_text().splitlines())
    if args.live:
        if args.untagged:
            parser.error('live runs require source tags')
        phases, pulled, written = read_host(root / 'host.log')
        tags = parse_tags((root / 'host.log').read_text().splitlines())
        frames = read_phone(root / 'phone.csv')
        rows = [live_summary(events, tags, frames, pulled, written,
                             p.start + 2_000_000_000, p.end - 2_000_000_000) for p in phases]
    else:
        spans = parse_capture((root / 'cap').read_text().splitlines())
        trace = (root / 'err').read_text().splitlines()
        tags = parse_tags(trace)
        submissions = parse_submissions(trace)
        rows = [summarize(events, arm, tags, None if args.untagged else submissions) for arm in spans]
        source_log = root / 'source.err'
        if source_log.exists():
            for line in source_log.read_text().splitlines():
                if line.startswith('source_mode=phase-'):
                    if (len(spans) != 1 or spans[0][0] not in ('short', 'source')
                            or (spans[0][0] == 'short' and args.untagged)):
                        parser.error('phase response requires one source or tagged short arm')
                    mode = line.split()[0].split('=')[1]
                    samples = None if spans[0][0] == 'source' else spans[0][-1]
                    rows[0].update(phase_response(events, samples, mode))
    if args.expect and [r['phase'] for r in rows] != args.expect.split(','):
        raise ValueError('arm sequence mismatch')
    if not args.live and not args.untagged and any(r['untagged'] for r in rows):
        raise ValueError('incomplete tag coverage, check source visibility')
    output = csv.DictWriter(sys.stdout, fieldnames=list(rows[0]))
    output.writeheader()
    output.writerows(rows)


if __name__ == '__main__':
    main()
