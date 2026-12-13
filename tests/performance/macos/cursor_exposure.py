"""Estimate the exposure of a shared cursor task to recorded synchronous work.

Uses physical mobile benchmark logs. No observed cursor arrival/draw samples are
assumed. No absolute timestamps are subtracted across endpoints or clock epochs.
"""
import argparse
from collections import defaultdict
from pathlib import Path
import re

from gop_trial import distribution, read_phone, windows


def exposure(spans, duration):
    """Fraction busy, mean and p99 residual (us) at a uniform time in disjoint spans."""
    if not spans or min(spans) < 0 or duration <= 0 or sum(spans) > duration:
        raise ValueError("invalid service coverage")
    # For each service of length d, a wait > x occupies max(d - x, 0) us.
    low, high = 0, max(spans)
    while low < high:
        mid = (low + high) // 2
        if sum(max(d - mid, 0) for d in spans) * 100 > duration:
            low = mid + 1
        else:
            high = mid
    return sum(spans) / duration, sum(d * d for d in spans) / (2 * duration), low


WRITE = re.compile(r'host wrote media frame frame_id=(\d+) .*quic_write_us=(\d+) capture_to_write_start_us=(\d+)')
RECEIPT = re.compile(r'host decoder receipt frame_id=(\d+) .*outcome=Decoded receipt_ns=(\d+)')


def envelopes(lines, wanted):
    """Bound previous read-to-feedback handoff via host write-start to receipt."""
    starts, finishes, ends = {}, {}, {}
    negotiated = False
    for line in lines:
        if "separate_cursor=true decoder_feedback=true" in line:
            negotiated = True
        if "host wrote media frame" in line:
            if (m := WRITE.search(line)) and (fid := int(m[1])) in wanted:
                if fid in starts:
                    raise ValueError("ambiguous host write")
                starts[fid] = fid + 1000 * int(m[3])
                finishes[fid] = starts[fid] + 1000 * int(m[2])
        elif "host decoder receipt" in line:
            if (m := RECEIPT.search(line)) and (fid := int(m[1])) in wanted:
                if fid in ends:
                    raise ValueError("ambiguous feedback")
                ends[fid] = int(m[2])
    if not negotiated or starts.keys() != wanted or ends.keys() != wanted:
        raise ValueError("expected separate cursor and complete decoded receipts")
    if any(ends[f] < finishes[f] for f in wanted):
        raise ValueError("invalid host timeline")
    return finishes, {f: (ends[f] - starts[f]) / 1000 for f in wanted}


def ms(values):
    return distribution([v / 1000 for v in values])


def measure(blocks, finishes, bounds):
    elapsed, spans, gaps, previous, replies = 0, [], [], [], []
    writes = []
    for block in blocks:
        if len(block) < 2:
            raise ValueError("too few traced inputs")
        prev = None
        for f in block:
            t = f.times
            if not {"decode_start_us", "decoded_us", "offered_us", "receiver_read_elapsed_us"} <= t.keys():
                raise ValueError("missing receiver stage")
            start, decoded, offer = t["decode_start_us"], t["decoded_us"], t["offered_us"]
            if f.recording == 1 or not start <= decoded <= offer:
                raise ValueError("screen recording or invalid decode timeline")
            if prev:
                gap = t["receiver_read_elapsed_us"] - prev.times["receiver_read_elapsed_us"]
                if gap < 0 or start < prev.times["offered_us"] or f.capture <= prev.capture:
                    raise ValueError("overlapping service or unordered input")
                if finishes[f.capture] < finishes[prev.capture]:
                    raise ValueError("host writes out of order")
                if gap >= 80_000:
                    writes.append((finishes[f.capture] - finishes[prev.capture]) / 1000)
                    gaps.append(gap)
                    previous.append(spans[-1])
                    replies.append(bounds[prev.capture])
            spans.append(offer - start)
            prev = f
        elapsed += block[-1].times["offered_us"] - block[0].times["decode_start_us"]
    busy, mean, p99 = exposure(spans, elapsed)
    return (f"n={len(spans)} sync_ms={ms(spans)} >=16.67={sum(d * 60 >= 1_000_000 for d in spans)} "
            f"busy={busy:.2%} modeled_mean/p99_ms={mean/1000:.2f}/{p99/1000:.2f} "
            f"read80={len(gaps)} write_intervals_ms={ms(writes)} "
            f"expanded50={sum(g - w >= 50_000 for g, w in zip(gaps, writes))} "
            f"previous_sync_ms={ms(previous)} "
            f"envelope_ms={ms(replies)} "
            f"margin30={sum(g - r >= 30_000 for g, r in zip(gaps, replies))}")


def analyze(run):
    frames = read_phone(run / "phone.csv")
    groups = defaultdict(list)
    for task, start, stop in windows(run.with_suffix(".log").read_text(), 2):
        if task != "static":
            groups[task].append([f for f in frames if start <= f.capture < stop])
    if not groups:
        raise ValueError("no nonstatic windows")
    wanted = {f.capture for blocks in groups.values() for block in blocks for f in block}
    with (run / "host.log").open() as lines:
        finishes, bounds = envelopes(lines, wanted)
    for task, blocks in groups.items():
        print(run.parent.name, task, measure(blocks, finishes, bounds))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", type=Path, nargs="+")
    for directory in parser.parse_args().runs:
        analyze(directory)
