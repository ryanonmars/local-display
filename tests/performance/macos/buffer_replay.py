"""Replay a one-frame playout budget on a physical 60 Hz trace.

Run with one or more run-0-HEIGHT directories. Observed intervals use actual
receiver drawable timestamps. Both modeled arms use identical decoded offers
and ideal fixed display ticks with zero render cost. Sweep four clock phases.
Neither predicts real display scheduling, codec backpressure or optical lag.

Only already decoded pictures can be superseded. Measure distinct capture
IDs, never repeated ticks. At every tick compare the buffered picture's
source timestamp to the freshest available one, weighting holds by duration.
This is additional content age in the model, not absolute latency. The cap
applies before quantizing to the next tick. Excess is the sum of time past
80 ms in each completed hold.
"""

import argparse
from bisect import bisect_left
from collections import deque
from pathlib import Path
from statistics import mean

from gop_trial import distribution, read_phone, windows
from recovery_replay import draw_slots


CAP_US = 1_000_000 / 60
MAX_LAG_NS = 2 * CAP_US * 1000


def deadlines(frames):
    """Absorb only recently observed jitter, up to one 60 Hz interval.

    Estimate lag relative to the best offer in the last 12 inputs (at
    most 250 ms). Only subtract elapsed times. Spend the lag range on
    earlier arrivals and subtract delay already paid by this picture.
    """
    recent = deque(maxlen=12)
    plan = []
    for frame in frames:
        now = frame.times["offered_us"]
        while recent and now - recent[0][0] > 250_000:
            recent.popleft()
        recent.append((now, frame.capture))
        differences = [(now - offer) - (frame.capture - stamp) / 1000 for offer, stamp in recent]
        age = max(differences)
        target = min(CAP_US, age - min(differences))
        plan.append((now, now + max(0, target - age)))
    return plan


def playout(plan, captures, hz, phase):
    """Yield tick, immediate picture ID and buffered picture ID (zero based)."""
    pending = deque(maxlen=3)
    tick = index = 0
    visible = None
    while index < len(plan) or pending:
        now = plan[0][0] + (tick + phase) * 1_000_000 / hz
        while index < len(plan) and plan[index][0] < now:
            pending.append(index)
            index += 1
        # Bypass buffering when it would leave content more than two
        # source intervals behind. A short wait after a long gap can be
        # very expensive if the picture on screen is already stale.
        if pending and visible is not None and captures[pending[-1]] - captures[visible] > MAX_LAG_NS:
            chosen = pending[-1]
        else:
            chosen = next((i for i in reversed(pending) if plan[i][1] < now), None)
        if chosen is not None:
            visible = chosen
            while pending and pending[0] <= chosen:
                pending.popleft()
        yield tick, index - 1, visible
        tick += 1


def cadence(ids, hz):
    # Exclude the incomplete intervals at both window boundaries.
    changes = [i for i in range(1, len(ids)) if ids[i-1] != ids[i]]
    if len(changes) < 2:
        raise ValueError("too few changes in a motion block")
    gaps = [(b - a) * 1000 / hz for a, b in zip(changes, changes[1:])]
    return dict(changes=len(changes), gaps_ms=distribution(gaps), holds=sum(g >= 80 for g in gaps),
                excess_ms=round(sum(max(0, g - 80) for g in gaps), 2))


def analyze(run, trim):
    blocks = windows(run.with_suffix(".log").read_text(), trim)
    frames = read_phone(run / "phone.csv")
    if not frames:
        raise ValueError("empty trace")
    draw_slots(frames)  # Validate recorded draw outcomes separately from modeling.
    if any(f.recording == 1 for f in frames):
        raise ValueError("screen-recorded trial")
    captures = [f.capture for f in frames]
    plan = deadlines(frames)
    for name, start, end in blocks:
        if name == "static":
            continue
        if start < captures[0] or end > captures[-1]:
            raise ValueError("trace does not cover motion block")
        lo, hi = bisect_left(captures, start), bisect_left(captures, end)
        shown = [f.times["presented_us"] for f in frames[lo:hi] if "presented_us" in f.times]
        if len(shown) < 2:
            raise ValueError("too few observed presentations")
        gaps = [(b - a) / 1000 for a, b in zip(shown, shown[1:])]
        offers = [offer for offer, _ in plan[lo:hi]]
        # Without tick quantization, even using the entire wait budget
        # leaves this many offer intervals with >=80 ms lacking new input.
        # Multiple dry intervals need not produce separate display holds.
        dry = sum(b - a >= 80_000 + CAP_US for a, b in zip(offers, offers[1:]))
        print(run, name, "observed gaps ms p50/p95/p99/max", distribution(gaps),
              "holds>=80", sum(g >= 80 for g in gaps), "offer_gaps>=80+budget", dry)
        for hz in (60, 120):
            for phase in (0.125, 0.375, 0.625, 0.875):
                # Score both policies over exactly the same receiver ticks.
                # Keep the pre-roll, including any outstanding deadlines.
                ticks = [(a, b) for _, a, b in playout(plan, captures, hz, phase) if lo <= a < hi]
                age = [(captures[a] - captures[b]) / 1e6 for a, b in ticks]
                print(f"  model {hz} Hz phase={phase} immediate={cadence([a for a, _ in ticks], hz)} "
                      f"adaptive={cadence([b for _, b in ticks], hz)} "
                      f"extra_age_ms mean={mean(age):.3f} p50/p95/p99/max={distribution(age)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--trim", type=float, default=2)
    args = parser.parse_args()
    for run in args.runs:
        analyze(run, args.trim)
