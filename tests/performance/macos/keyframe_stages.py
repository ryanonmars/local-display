"""Compare sync and matched delta frames and localize 80 ms drawable holds.

Usage: python3 keyframe_stages.py RUN_DIR [--schedule RUN.log] [--json]
Reads host.log, phone.csv and either GOP markers or external workload records
(block N style startS endS actual_startS, finished endS). Use motion windows.
Each keyframe gets at most one unused delta 100–600 ms earlier in the same
window, >=100 ms after any prior sync, with a similar host capture interval
(±2 ms). Selection never uses read, decode or presentation outcomes. This
controls cadence, not scene complexity or Wi-Fi conditions. Observational
contrasts do not establish causality. All intervals use one local clock.
Capture intervals describe *transmitted* IDs. Separate raw callback evidence
is available if the external workload trace includes the host's tag records.
The drawable interval assigned to a sync or control spans the previous and
next presentations around that input, including superseded pictures.
On legacy receiver traces without replacement markers, intervals containing
an unaccounted input are excluded from drawable statistics.
"""
import argparse
from bisect import bisect_left
from collections import Counter, defaultdict
import json
import math
from pathlib import Path

from gop_trial import read_events, read_host, read_phone, windows
from rate_matrix import checked_rows, describe


def tagged_lines(lines, callbacks):
    """Collect pre-admission IDs when host tag tracing is enabled."""
    for line in lines:
        if line.startswith("tag "):
            _, stamp, *_ = line.split()
            stamp = int(stamp)
            if callbacks and stamp <= callbacks[-1]:
                raise ValueError("unordered capture callbacks")
            callbacks.append(stamp)
        yield line


def elapsed(a, b):
    if a is None or b is None:
        return None
    if a > b:
        raise ValueError("nonmonotonic stage timestamps")
    return (b - a) / 1000


def timings(a, b, pulled, written):
    """One input transition. Capture spacing includes pre-encode drops."""
    aw, aw_cost = written[a.capture]
    bw, bw_cost = written[b.capture]
    encode, pts = pulled[b.capture][1:]
    previous_pts = pulled[a.capture][2]
    read = elapsed(a.times.get("receiver_read_elapsed_us"), b.times.get("receiver_read_elapsed_us"))
    enqueue = elapsed(aw, bw)
    return dict(
        kB=b.size / 1000,
        source=(pts - previous_pts) / 1e6 if previous_pts and pts and pts > previous_pts else None,
        capture=(b.capture - a.capture) / 1e6,
        encode=encode / 1000 if encode else None,
        before_write_other=(bw - bw_cost - b.capture // 1000 - encode) / 1000 if encode else None,
        write_call=bw_cost / 1000,
        write_start=elapsed(aw - aw_cost, bw - bw_cost),
        enqueue=enqueue,
        read=read,
        # A difference of two short intervals, not network latency. Includes
        # sender buffering, transport and receiver read-loop scheduling.
        read_gap_growth=read - enqueue if read is not None and max(read, enqueue) <= 2000 else None,
        previous_decode=elapsed(a.times.get("decode_start_us"), a.times.get("decoded_us")),
        decode=elapsed(b.times.get("decode_start_us"), b.times.get("decoded_us")),
        decoded=elapsed(a.times.get("decoded_us"), b.times.get("decoded_us")),
        offered_to_draw=elapsed(b.times.get("offered_us"), b.times.get("draw_start_us")),
        acquire=elapsed(b.times.get("acquire_start_us"), b.times.get("acquired_us")),
        gpu=elapsed(b.times.get("gpu_start_us"), b.times.get("gpu_end_us")),
        submit_to_shown=elapsed(b.times.get("submit_us"), b.times.get("presented_us")),
        drawable=None,
    )


def matches(rows):
    """Nearest host-cadence match, breaking ties in favor of the closest control."""
    last_key = 0
    for i, f in enumerate(rows):
        if not f.keyframe or not i:
            continue
        options = []
        gap = f.capture - rows[i - 1].capture
        for j in range(i - 1, last_key, -1):
            age = f.capture - rows[j].capture
            if age > 600_000_000 or rows[j].capture - rows[last_key].capture < 100_000_000:
                break
            diff = abs(gap - (rows[j].capture - rows[j - 1].capture))
            if age >= 100_000_000 and diff <= 2_000_000:
                options.append((diff, age, j))
        if options:
            yield i, min(options)[2]
        last_key = i


def first_gap(steps):
    """Earliest stage containing a single >=50 ms interval, not a cause."""
    for stage in ("capture", "write_start", "enqueue", "read", "decoded"):
        gaps = [step[stage] for step in steps]
        if any(g is None for g in gaps):
            return "unknown"
        if max(gaps) >= 50:
            return stage
    return "later_or_distributed"


def note_hold(counts, previous, frames, span, callbacks):
    """Classify once per drawable gap, retaining all skipped inputs."""
    counts["holds"] += 1
    sync = any(f.keyframe for f in frames)
    kind = "sync" if sync else "delta"
    counts[kind + "_holds"] += 1
    counts[kind + "_first_" + first_gap(span)] += 1
    if sync and not frames[-1].keyframe:
        counts["crossed_unshown_sync"] += 1
    if callbacks:
        lo = bisect_left(callbacks, previous.capture)
        hi = bisect_left(callbacks, frames[-1].capture)
        if (hi >= len(callbacks) or callbacks[hi] != frames[-1].capture
                or callbacks[lo] != previous.capture):
            raise ValueError("missing callback at drawable hold boundary")
        counts["tagged_holds"] += 1
        if any(callbacks[j] - callbacks[j - 1] >= 50_000_000 for j in range(lo + 1, hi + 1)):
            counts["raw_callback50"] += 1
        elif any(s["capture"] >= 50 for s in span):
            counts["admission50"] += 1
    reads = [step["read"] for step in span]
    if None in reads:
        return
    counts["complete_hold_reads"] += 1
    longest = max(reads)
    if longest >= 50:
        counts["holds_with_read50"] += 1
        if any(f.keyframe and read == longest for f, read in zip(frames, reads)):
            counts["sync_at_largest_read50"] += 1
        prev = [s["previous_decode"] for s in span if s["read"] == longest]
        if None not in prev and max(prev) < 10:
            counts["largest_read50_after_decode_under10"] += 1


def analyze_block(rows, pulled, written, callbacks=(), legacy=False):
    if len(rows) < 2 or any(a.capture >= b.capture for a, b in zip(rows, rows[1:])):
        raise ValueError("missing or non-increasing capture IDs")
    steps = [None] + [timings(a, b, pulled, written) for a, b in zip(rows, rows[1:])]
    counts = Counter(inputs=len(rows), syncs=sum(f.keyframe for f in rows), blocks=1,
                     holds=0, sync_holds=0, delta_holds=0)
    counts["screen_recording"] = sum(f.recording == 1 for f in rows)
    counts["unknown_recording"] = sum("submit_us" in f.times and f.recording not in (0, 1) for f in rows)
    last = None
    for i, frame in enumerate(rows):
        if "presented_us" not in frame.times:
            if not any(key in frame.times for key in ("replaced_us", "skipped", "render_failed_us")):
                if not legacy:
                    raise ValueError("missing drawable outcome")
                counts["unaccounted_legacy_inputs"] += 1
                last = None
            continue
        counts["presented"] += 1
        if last is not None:
            gap = elapsed(rows[last].times["presented_us"], frame.times["presented_us"])
            if not gap:
                raise ValueError("ambiguous drawable order")
            span = steps[last + 1:i + 1]
            counts["drawable_intervals"] += 1
            for step in span:
                step["drawable"] = gap
            if gap >= 80:
                note_hold(counts, rows[last], rows[last + 1:i + 1], span, callbacks)
        last = i
    if not counts["drawable_intervals"]:
        raise ValueError("incomplete presentation history")
    pairs = [(steps[i], steps[j]) for i, j in matches(rows)]
    counts["pairs"] = len(pairs)
    return counts, pairs


def report(pairs):
    result = {}
    if not pairs:
        return result
    for metric in pairs[0][0]:
        values = [(k[metric], d[metric]) for k, d in pairs if None not in (k[metric], d[metric])]
        row = dict(n=len(values))
        if values:
            for label, data in (("sync", [k for k, _ in values]), ("delta", [d for _, d in values]),
                                ("difference", [k - d for k, d in values])):
                describe(row, label, data)
            if metric in ("drawable", "read"):
                row["sync80"] = sum(k >= 80 for k, _ in values)
                row["delta80"] = sum(d >= 80 for _, d in values)
        result[metric] = row
    return result


def analyze(root, schedule, trim):
    host = root / "host.log"
    callbacks = []
    if not math.isfinite(trim) or trim < 0:
        raise ValueError("invalid trim")
    if schedule:
        blocks = windows(schedule.read_text(), trim)
        with host.open() as lines:
            _, _, pulled, written = read_events(tagged_lines(lines, callbacks))
    else:
        phases, pulled, written = read_host(host)
        margin = round(trim * 1e9)
        blocks = [(p.name, p.start + margin, p.end - margin) for p in phases]
    phone = root / "phone.csv"
    frames = read_phone(phone)
    if not frames:
        raise ValueError("empty receiver trace")
    with phone.open() as trace:
        trace.readline()
        header = trace.readline().strip().split(",")
    legacy = "presentation_skipped" not in header and "replaced_us" not in header
    totals, pairs = defaultdict(Counter), defaultdict(list)
    for label, start, end in blocks:
        if label == "static":
            continue
        rows = checked_rows(frames, pulled, written, start, end)
        counts, sample = analyze_block(rows, pulled, written, callbacks, legacy)
        totals[label].update(counts)
        pairs[label].extend(sample)
    if not totals:
        raise ValueError("no motion blocks")
    return {name: dict(counts=counts, matched=report(pairs[name])) for name, counts in totals.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--schedule", type=Path)
    parser.add_argument("--trim", type=float, default=2)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    try:
        results = analyze(args.directory, args.schedule, args.trim)
    except (OSError, ValueError, OverflowError, KeyError) as error:
        parser.error(str(error))
    if args.json:
        print(json.dumps(results, indent=2))
        return
    print("All holds >=80 ms. First stage with an individual gap >=50 ms. "
          "Matched units in ms except kB. Read gap growth is a spacing change, not transit time.")
    for label, result in results.items():
        print(label, dict(result["counts"]))
        print("  metric                  pairs   sync p50/p95   delta p50/p95   paired diff p50/p95")
        for metric, row in result["matched"].items():
            print(f"  {metric:23} {row['n']:5}", end=" ")
            for series in ("sync", "delta", "difference"):
                if row["n"]:
                    print(f"{row[series+'_p50']:7.2f}/{row[series+'_p95']:7.2f}", end=" ")
            if "sync80" in row:
                print(f" >=80 ms sync/delta {row['sync80']}/{row['delta80']}", end="")
            print()


if __name__ == "__main__":
    main()
