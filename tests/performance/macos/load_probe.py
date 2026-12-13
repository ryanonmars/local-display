"""Validate fixed-time filler interventions and compare complete ABBA/BAAB cycles."""
import argparse
import re
from pathlib import Path

from gop_trial import distribution, read_phone, windows

BLOCK_NS = 5_000_000_000
MARKER = re.compile(r"load trial frame_id=(\d+) block=(\d+) added=(\d+)")
RECEIPT = re.compile(r"host decoder receipt frame_id=(\d+) sync=\w+ outcome=Decoded receipt_ns=(\d+)")


def validate_markers(rows, frames, order):
    if order not in ("ABBA", "BAAB") or not frames or len(rows) != len(frames):
        raise ValueError("invalid order or incomplete sender/receiver trace")
    start = frames[0].capture
    previous = -1
    for row, f in zip(rows, frames):
        block = (f.capture - start) // BLOCK_NS
        added = 32000 if order[block % 4] == "B" else 0
        if (row != (f.capture, block, added) or f.capture <= previous
                or f.size <= added or f.recording == 1):
            raise ValueError("invalid padding, recording or nonunique capture")
        previous = f.capture
    return start


def pressure_blocks(run, order):
    frames = read_phone(run / "phone.csv")
    markers = []
    receipts = {}
    with (run / "host.log").open() as log:
        for line in log:
            if match := MARKER.search(line):
                markers.append(tuple(map(int, match.groups())))
            if match := RECEIPT.search(line):
                fid, done = map(int, match.groups())
                if fid in receipts or done < fid:
                    raise ValueError("ambiguous feedback")
                receipts[fid] = done
    [(_, left, right)] = windows(run.with_suffix(".log").read_text(), 2)
    # A stop can race the last three admitted writes. Accept only an
    # unreceived suffix strictly beyond both the trace and trimmed window.
    suffix = markers[len(frames):]
    if len(suffix) > 3 or any(not frames or fid <= max(right, frames[-1].capture)
                              for fid, _, _ in suffix):
        raise ValueError("unexpected in-flight media beyond receiver trace")
    start = validate_markers(markers[:len(frames)], frames, order)
    # Whole cycles only. Assign each gap to its ending capture, including
    # transitions. Never drop a long gap just because it crosses a boundary.
    cycle = 4 * BLOCK_NS
    begin = start + ((left - start + cycle - 1) // cycle) * cycle
    end = start + (right - start) // cycle * cycle
    if end <= begin:
        raise ValueError("no full cycle")
    records = []
    last = None
    for f, (_, block, added) in zip(frames, markers):
        stamp = f.times.get("presented_us")
        gap = None
        if stamp is not None:
            if last is not None:
                gap = (stamp - last) / 1000
                if gap <= 0:
                    raise ValueError("invalid presentation order")
            last = stamp
        if begin <= f.capture < end:
            if f.capture not in receipts:
                raise ValueError("missing decoder receipt")
            records.append((block, order[block % 4], f.size - added, added, gap,
                            (receipts[f.capture] - f.capture) / 1e6, f.keyframe))
    if {r[0] for r in records} != set(range((begin-start)//BLOCK_NS, (end-start)//BLOCK_NS)):
        raise ValueError("unobserved load block")
    return records


def report(records):
    seconds = len({r[0] for r in records}) * BLOCK_NS / 1e9
    gaps = [r[4] for r in records if r[4] is not None]
    return dict(seconds=seconds, coded_mbps=round(sum(r[2] for r in records)*8e-6/seconds, 2),
                offered_mbps=round(sum(r[2]+r[3] for r in records)*8e-6/seconds, 2),
                gaps=distribution(gaps), severe=sum(g >= 80 for g in gaps),
                feedback_age=distribution([r[5] for r in records]),
                keyframes=sum(r[6] for r in records), gap_count=len(gaps))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("order", choices=("ABBA", "BAAB"))
    args = parser.parse_args()
    data = pressure_blocks(args.run, args.order)
    for arm in "AB":
        print(arm, report([r for r in data if r[1] == arm]))
