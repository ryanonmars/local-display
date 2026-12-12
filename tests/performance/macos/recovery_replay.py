"""Replay drawable selection against an Apple receiver trace and soak log.

Run with PHONE_CSV SOAK_LOG [--trim 2]. Requires a complete, ordered 60 Hz
trace with the post-decode mailbox and drawable-acquisition timestamps.

Only the observed policy was measured. Keep every decode, recorded draw
opportunity, skipped presentation and presentation timestamp fixed. A policy
can remove a draw or reuse an acquired drawable for a picture already offered
at that instant. It cannot create extra opportunities or speed up the GPU.
Latch is optimistic about texture preparation and replacement cost. Never
use the eventual presentation result to decide which picture to take.

Gate on added age (offer lag vs. recent best + offer-to-acquire wait).
Suppress leaves the prior picture visible. Latch takes the newest offer
instead, cancelling its original draw. Both leave a lone final offer alone.
Report changed source timestamps at observed motion slots, weighted by
observed dwell for the mean. Positive is newer. This is not display latency.
Also check for regressions vs. observed before quiet periods or at exit.
"""

import argparse
from bisect import bisect_left
from collections import deque
from dataclasses import dataclass
import math
from pathlib import Path

from gop_trial import Frame, distribution, drawable_recovery, read_phone, windows


@dataclass(frozen=True)
class Slot:
    index: int
    newest: int
    excess_us: float
    shown_us: int | None


def draw_slots(frames):
    """Estimate excess age from the recent low watermark of elapsed intervals.

    The two monotonic clocks may have unrelated epochs. Compare short deltas
    only. Reset after inactivity and retain a bounded two-second history.
    The recorded time between offer and acquisition adds local waiting.
    """
    offers = [f.times["offered_us"] for f in frames]
    history = deque(maxlen=256)
    slots = []
    last_shown = last_submit = 0

    def age_gain(i, j):
        return (offers[i] - offers[j]) - (frames[i].capture - frames[j].capture) / 1000

    for i, f in enumerate(frames):
        if (not f.capture or "render_failed_us" in f.times or f.times["decoded_us"] > offers[i]
                or i and (f.capture <= frames[i - 1].capture or offers[i] < offers[i - 1])):
            raise ValueError("requires ordered, distinct capture IDs and decoded offers")
        if i and (f.capture - frames[i - 1].capture > 250_000_000 or offers[i] - offers[i - 1] > 2_000_000):
            history.clear()
        while history and offers[i] - offers[history[0]] > 2_000_000:
            history.popleft()
        while history and age_gain(i, history[-1]) <= 0:
            history.pop()
        history.append(i)

        t = f.times
        if "submit_us" not in t:
            if ("presented_us" in t or "skipped" in t or "replaced_us" not in t
                    or i + 1 == len(offers) or t["replaced_us"] < offers[i]):
                raise ValueError("missing draw outcome")
            continue
        shown = t.get("presented_us")
        if (not offers[i] <= t["draw_start_us"] <= t["acquired_us"] <= t["submit_us"]
                or t["draw_start_us"] < last_submit or "replaced_us" in t
                or i + 1 < len(offers) and offers[i + 1] < t["draw_start_us"]
                or (shown is None) != ("skipped" in t)
                or shown is not None and (shown <= last_shown or shown < t["submit_us"])):
            raise ValueError("inconsistent drawable timing")
        last_submit = t["submit_us"]
        if shown is not None:
            last_shown = shown
        # Timestamp ties are ambiguous. Only an earlier offer is eligible.
        newest = bisect_left(offers, t["acquired_us"], i + 1) - 1
        age = age_gain(i, history[0]) + t["acquired_us"] - offers[i]
        slots.append(Slot(i, newest, age, shown))
    return slots


def replay(slots, policy, threshold_us):
    """Yield the original slot and the candidate picture index (None if idle)."""
    if policy not in ("observed", "suppress", "latch") or not 0 <= threshold_us < math.inf:
        raise ValueError("invalid policy or threshold")
    consumed = -1
    for slot in slots:
        picture = slot.index
        if picture <= consumed:
            # The mailbox was emptied early. No distinct picture for this wake.
            picture = None
        elif policy != "observed" and slot.newest > picture and slot.excess_us >= threshold_us:
            picture = slot.newest if policy == "latch" else None
        if picture is not None:
            consumed = picture
        yield slot, picture


def score(frames, choices, blocks):
    """Score motion in the same observed slots, keeping the old image on a skip."""
    # Count failed presentations as submissions but leave the last successful
    # drawable visible, even across block boundaries. Also audit quiet periods.
    submitted = 0
    shown_slots = []
    for slot, candidate in choices:
        submitted += candidate is not None
        if slot.shown_us is not None:
            shown_slots.append((slot, candidate))
    choices = shown_slots
    stamps = [frames[s.index].capture for s, _ in choices]
    gaps, holds, gains = [], [], []
    gain_ms2 = duration = 0
    terminal_losses = 0
    displayed = []
    visible = None
    for j, (slot, candidate) in enumerate(choices):
        if candidate is not None:
            visible = candidate
        displayed.append(visible)
        quiet = j + 1 == len(choices) or stamps[j + 1] - stamps[j] > 250_000_000
        if quiet and (visible is None or visible < slot.index):
            terminal_losses += 1

    shown = 0
    for task, start, end in blocks:
        if task == "static":
            continue
        if not frames or frames[0].capture > start or frames[-1].capture < end:
            raise ValueError("trace does not cover motion block")
        drawables = []
        first, limit = bisect_left(stamps, start), bisect_left(stamps, end)
        for j in range(first, limit):
            s, candidate = choices[j]
            if displayed[j] is None:
                raise ValueError("motion block starts before candidate can display a picture")
            gain = (frames[displayed[j]].capture - stamps[j]) / 1e6
            if gain:
                gains.append(gain)
            if j + 1 < limit:
                dwell = (choices[j + 1][0].shown_us - s.shown_us) / 1000
                duration += dwell
                gain_ms2 += gain * dwell
            if candidate is not None:
                visible = frames[candidate]
                drawables.append(Frame(visible.sequence, visible.capture, visible.keyframe, visible.size,
                                       visible.recording, {"presented_us": s.shown_us}))
        if len(drawables) < 2:
            raise ValueError("insufficient drawable coverage in motion block")
        shown += len(drawables)
        gaps.extend((b.times["presented_us"] - a.times["presented_us"]) / 1000
                    for a, b in zip(drawables, drawables[1:]))
        holds.extend(drawable_recovery(drawables))

    if not duration:
        raise ValueError("no scored motion")
    return dict(shown=shown, gaps=gaps, holds=holds, gains=gains, gain_ms=gain_ms2 / duration,
                terminal_losses=terminal_losses, submitted=submitted)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phone", type=Path)
    parser.add_argument("log", type=Path)
    parser.add_argument("--trim", type=float, default=2)
    args = parser.parse_args()
    try:
        frames = read_phone(args.phone)
        blocks = windows(args.log.read_text(), args.trim)
        slots = draw_slots(frames)
        print(f"{len(frames)} decoded, {len(slots)} submitted, "
              f"{sum(s.newest > s.index for s in slots)} newer at acquisition.")
        print("Only observed was measured. Fixed-slot replay. Values in ms, p50/p95/p99/max.")
        for policy, threshold in [("observed", 0), ("suppress", 50_000), ("latch", 50_000),
                                  ("latch", 1e6 / 60), ("latch", 0)]:
            stats = score(frames, replay(slots, policy, threshold), blocks)
            recovered = [v for _, _, v in stats["holds"] if v is not None]
            print(f"{policy} gate={threshold / 1000:.2f} whole-run submits={stats['submitted']} "
                  f"terminal regressions={stats['terminal_losses']} motion draws={stats['shown']} "
                  f"gaps={distribution(stats['gaps'])} holds>=80={len(stats['holds'])} "
                  f"recovered={len(recovered)} recovery={distribution(recovered)}")
            print(f"  Changed slots={len(stats['gains'])} capture-time gain={distribution(stats['gains'])} "
                  f"time-weighted mean gain={stats['gain_ms']:.4f}")
            if stats["holds"]:
                worst = max(stats["holds"], key=lambda event: event[0])
                triple = "/".join("unavailable" if v is None else f"{v:.2f}" for v in worst)
                print(f"  Longest hold/added age/relative recovery={triple}")
    except (OSError, ValueError, KeyError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
