"""Analyze the per-frame receiver trace from a physical Apple device.

Usage: python3 gop_trial.py host.log phone.csv [--trim 2]
       python3 gop_trial.py schedule.log receiver.csv --schedule
Timestamps are differenced on each endpoint and clock separately. Host capture
IDs assign receiver frames to a trial and join encoder metadata. Keep all inputs
in receiver sequence, including inputs superseded before presentation.
"""
import argparse
import csv
import math
import re
from bisect import bisect_right
from collections import Counter
from dataclasses import dataclass
from pathlib import Path


@dataclass
class Phase:
    name: str
    start: int
    end: int
    gop: int
    rate: str


@dataclass
class Frame:
    sequence: int
    capture: int
    keyframe: bool
    size: int
    recording: int | None
    times: dict


STAGES = ("host_write", "receiver_read_elapsed_us", "decoded_us", "submit_us", "presented_us")
METAL_TIMES = ("offered_us", "draw_start_us", "acquire_start_us", "acquired_us",
               "gpu_start_us", "gpu_end_us", "completion_us", "replaced_us", "render_failed_us")
LABELS = ("sync", "crossed sync", "delta +1", "delta +2", "other delta")


def distribution(values):
    ordered = sorted(values)
    if not ordered:
        return "unavailable"
    return "/".join(f"{ordered[math.ceil(len(ordered) * q) - 1]:.2f}" for q in (.5, .95, .99, 1))


def windows(log, trim):
    """Validate an external workload schedule and return trimmed host time ranges in ns."""
    if not math.isfinite(trim) or trim < 0:
        raise ValueError("invalid trim")
    blocks = []
    end = 0
    finished = False
    for line in log.splitlines():
        if line.startswith("block "):
            _, index, task, start, stop, actual = line.split()
            a, b, actual = float(start), float(stop), float(actual)
            left = max(a + trim, actual)
            if (finished or int(index) != len(blocks) or not end <= a < b < math.inf
                    or not a <= actual < b or left >= b - trim):
                raise ValueError("invalid or incomplete workload block")
            blocks.append((task, round(left * 1e9), round((b - trim) * 1e9)))
            end = b
        elif line.startswith("finished "):
            _, stamp, *_ = line.split()
            if finished or not end <= float(stamp) < math.inf:
                raise ValueError("invalid workload finish time")
            finished = True
    if not blocks or not finished:
        raise ValueError("missing completed workload log")
    return blocks


def read_events(lines):
    """Parse timing records, including sessions with an external workload schedule."""
    starts = []
    end = None
    pulled = {}
    written = {}
    for line in lines:
        if "gop_trial " in line:
            values = dict(re.findall(r"(\w+)=([^\s,]+)", line.split("gop_trial ", 1)[1]))
            if "invalid_phase" in values:
                raise ValueError(f"encoder rejected trial phase {values['invalid_phase']} "
                                 f"with status {values.get('status')}")
            if "start_frame_id" in values:
                if end is not None:
                    raise ValueError("multiple trials in this host file")
                starts.append((values["phase"], int(values["start_frame_id"]), int(values["gop_seconds"]), values["rate"]))
            if "end_frame_id" in values:
                if end is not None:
                    raise ValueError("multiple trial end markers")
                end = int(values["end_frame_id"])
        elif "host pulled encoded frame " in line or "host wrote media frame " in line:
            v = dict(re.findall(r"(\w+)=(\w+)", line))
            fid = int(v["frame_id"])
            if "host pulled encoded frame " in line:
                # A static recovery can reuse a capture ID. Omit ambiguous joins.
                pulled[fid] = None if fid in pulled else (
                    v["keyframe"] == "true", int(v["encode_us"]),
                    int(v["source_pts_ns"]) if "source_pts_ns" in v else None)
            else:
                age = v.get("capture_to_write_start_us")
                write = int(v["quic_write_us"])
                written[fid] = None if fid in written or age is None else (fid // 1000 + int(age) + write, write)
    return starts, end, pulled, written


def read_host(path):
    with path.open() as lines:
        starts, end, pulled, written = read_events(lines)
    if not starts or end is None:
        raise ValueError("host trace missing phase or end marker")
    ends = [s[1] for s in starts[1:]] + [end]
    if any(s[1] >= e for s, e in zip(starts, ends)):
        raise ValueError("non-increasing trial boundaries")
    return [Phase(s[0], s[1], e, s[2], s[3]) for s, e in zip(starts, ends)], pulled, written


def read_phone(path):
    with path.open(newline="") as file:
        m = re.fullmatch(r"# omitted=(\d+)", file.readline().strip())
        if not m or int(m[1]):
            raise ValueError("phone trace missing its completeness marker or contains omitted inputs")
        frames = []
        for row in csv.DictReader(file):
            seq = int(row["sequence"])
            if seq != len(frames) + 1:
                raise ValueError(f"receiver input sequence is incomplete at {seq}")
            times = {k: int(row[k]) for k in (*STAGES[1:], "decode_start_us", *METAL_TIMES)
                     if row.get(k)}
            if row.get("presentation_skipped") == "1":
                times["skipped"] = 1
            key, recording = row["keyframe"], row["scene_capture_state"]
            if key not in ("0", "1") or recording not in ("", "-1", "0", "1"):
                raise ValueError(f"invalid keyframe or screen capture state at input {seq}")
            frames.append(Frame(seq, int(row["host_capture_id"]), key == "1", int(row["avcc_bytes"]),
                                int(recording) if recording else None, times))
    return frames


def gaps_by_keyframe(frames, stage):
    """Classify intervals in the order the stage actually completed.

    A keyframe between consecutive output IDs had no output between those two
    timestamps. Its absence is visible even when its following delta was shown.
    Skip non-increasing source order rather than misclassifying a reordered gap.
    """
    outputs = sorted((f.times[stage], f.sequence) for f in frames if stage in f.times)
    keys = [f.sequence for f in frames if f.keyframe]
    groups = {name: [] for name in LABELS}
    out_of_order = 0
    for (first, prev), (second, seq) in zip(outputs, outputs[1:]):
        if seq <= prev:
            out_of_order += 1
            continue
        i = bisect_right(keys, seq)
        last_key = keys[i - 1] if i else None
        if seq == last_key:
            label = "sync"
        elif last_key is not None and prev < last_key < seq:
            label = "crossed sync"
        elif last_key is not None and seq - last_key <= 2:
            label = f"delta +{seq - last_key}"
        else:
            label = "other delta"
        groups[label].append(((second - first) / 1000, second))
    return groups, out_of_order


def off_sync_holds(rows, pulled, written, threshold_ms):
    """Join ordinary drawable holds to both endpoints' *own* clock intervals."""
    groups, _ = gaps_by_keyframe(rows, "presented_us")
    endings = {end for gap, end in groups["other delta"] if gap >= threshold_ms}
    displayed = sorted((f for f in rows if "presented_us" in f.times),
                       key=lambda f: f.times["presented_us"])
    for a, b in zip(displayed, displayed[1:]):
        drawable_ms = (b.times["presented_us"] - a.times["presented_us"]) / 1000
        if b.times["presented_us"] not in endings or b.sequence <= a.sequence or drawable_ms < threshold_ms:
            continue
        pa, pb = pulled.get(a.capture), pulled.get(b.capture)
        wa, wb = written.get(a.capture), written.get(b.capture)
        yield {
            "ending_capture_id": b.capture,
            "input_steps": b.sequence - a.sequence,
            "source_pts_ms": (pb[2] - pa[2]) / 1e6 if pa and pb and None not in (pa[2], pb[2]) else None,
            "capture_id_ms": (b.capture - a.capture) / 1e6,
            "write_ms": (wb[0] - wa[0]) / 1000 if wa and wb else None,
            "read_ms": (b.times["receiver_read_elapsed_us"] - a.times["receiver_read_elapsed_us"]) / 1000
            if "receiver_read_elapsed_us" in a.times and "receiver_read_elapsed_us" in b.times else None,
            "drawable_ms": drawable_ms,
        }


def midpoint_presentations(frames):
    """Drawable gap spanning the midpoint in source time between two actual keys."""
    keys = [f.capture for f in frames if f.keyframe]
    midpoints = [(a + b) // 2 for a, b in zip(keys, keys[1:]) if a < b]
    outputs = sorted((f.times["presented_us"], f.capture) for f in frames if "presented_us" in f.times)
    gaps = []
    i = 0
    for (t, capture), (next_t, next_capture) in zip(outputs, outputs[1:]):
        while i < len(midpoints) and midpoints[i] <= next_capture:
            if capture < midpoints[i]:
                gaps.append((next_t - t) / 1000)
            i += 1
    return gaps


def drawable_recovery(frames):
    """Return hold, added age, and relative recovery time in ms for 60 Hz motion.

    Subtract elapsed intervals on two monotonic clocks, never their epochs.
    Assume negligible relative clock drift over at most two seconds. This is
    relative to the last pre-hold drawable, which may itself have been stale.
    """
    shown = sorted((f.times["presented_us"], f.capture) for f in frames if "presented_us" in f.times)
    for i, ((t0, c0), (t1, c1)) in enumerate(zip(shown, shown[1:])):
        if t1 - t0 < 80_000:
            continue
        gap = (t1 - t0) / 1000
        if not c0 or c1 <= c0 or gap > 2000:
            yield gap, None, None
            continue
        added = gap - (c1 - c0) / 1e6
        # Require five fresh, distinct consecutive drawable reports. Do not
        # treat a replayed capture ID, a trace ending or a timeout as recovery.
        count = 0
        previous = c0
        recovered = None
        for j in range(i + 1, len(shown)):
            stamp, capture = shown[j]
            elapsed = (stamp - t0) / 1000
            if elapsed > 2000 or capture <= previous:
                break
            previous = capture
            count = count + 1 if elapsed - (capture - c0) / 1e6 <= 1000 / 60 else 0
            if count == 5:
                recovered = (shown[j - 4][0] - t0) / 1000
                break
        yield gap, added, recovered


def summarize(phase, frames, pulled, written, trim):
    start, end = phase.start + round(trim * 1e9), phase.end - round(trim * 1e9)
    rows = [f for f in frames if start <= f.capture < end]
    if len(rows) < 2 or any(b.sequence != a.sequence + 1 for a, b in zip(rows, rows[1:])):
        raise ValueError(f"phase {phase.name} lacks a contiguous range of receiver input")
    left_ms = (rows[0].capture - start) / 1e6
    right_ms = (end - rows[-1].capture) / 1e6
    midpoint_gaps = midpoint_presentations(rows)
    keys = [f for f in rows if f.keyframe]
    periods = [(b.capture - a.capture) / 1e6 for a, b in zip(keys, keys[1:])]
    submitted = [f for f in rows if "submit_us" in f.times]
    print(f"\nPhase {phase.name}   GOP {phase.gop} s   rate {phase.rate}   "
          f"{(end - start) / 1e9:.2f} s   {len(rows)} inputs")
    print(f"  Phase start to first input capture {left_ms:.2f} ms; "
          f"last input capture to phase end {right_ms:.2f} ms")
    print(f"  Recording state at submissions: "
          f"{dict(Counter(str(f.recording) for f in submitted))} (-1 unknown, 0 inactive, 1 active)")
    print(f"  Sync frames {len(keys)}, capture-ID spacing ms {distribution(periods)}, "
          f"keyframe kB {distribution([f.size / 1000 for f in keys])}")
    print(f"  Drawable gaps spanning the source-time midpoint of successive actual keys ms "
          f"{distribution(midpoint_gaps)}; >=50ms {sum(d >= 50 for d in midpoint_gaps)}/{len(midpoint_gaps)}, "
          f">=80ms {sum(d >= 80 for d in midpoint_gaps)}/{len(midpoint_gaps)}")
    print("  Outcomes: " + ", ".join(f"{k} {sum(k in f.times for f in rows)}"
                                     for k in ("decoded_us", "submit_us", "presented_us")))
    for key in (True, False):
        subset = [f for f in rows if f.keyframe == key]
        encodes, writes, decodes = [], [], []
        for f in subset:
            if p := pulled.get(f.capture):
                if p[0] != key:
                    raise ValueError(f"keyframe mismatch for host frame {f.capture}")
                encodes.append(p[1] / 1000)
            if w := written.get(f.capture):
                f.times["host_write"] = w[0]
                writes.append(w[1] / 1000)
            if {"decoded_us", "decode_start_us"} <= f.times.keys():
                decodes.append((f.times["decoded_us"] - f.times["decode_start_us"]) / 1000)
        print(f"  {'Sync' if key else 'Delta'} latencies ms: encode {distribution(encodes)} (n={len(encodes)}), "
              f"QUIC write {distribution(writes)} (n={len(writes)}), "
              f"decode start to offer {distribution(decodes)} (n={len(decodes)})")
    for stage in STAGES:
        if not any(stage in f.times for f in rows):
            continue
        if stage == "host_write" and not all(stage in f.times for f in rows):
            print("  Host write gap breakdown unavailable: incomplete or ambiguous per-frame joins.")
            continue
        groups, disorder = gaps_by_keyframe(rows, stage)
        print(f"  {stage} gaps ms (p50/p95/p99/max). Non-increasing output IDs: {disorder}")
        stalls = []
        for name, observations in groups.items():
            if not observations:
                continue
            gaps = [d for d, _ in observations]
            print(f"    {name:12} {distribution(gaps):29} >=50ms {sum(d >= 50 for d in gaps)}/{len(gaps)}, "
                  f">=80ms {sum(d >= 80 for d in gaps)}/{len(gaps)}")
            stalls.extend(t for d, t in observations if d >= 50)
        if stage == "presented_us":
            stalls.sort()
            print("    Time between >=50ms drawable gaps ms: " +
                  distribution([(b - a) / 1000 for a, b in zip(stalls, stalls[1:])]))
            holds = list(drawable_recovery(rows))
            if holds:
                ages = [a for _, a, _ in holds if a is not None]
                recovered = [r for _, _, r in holds if r is not None]
                print(f"    >=80ms holds: relative age change ms {distribution(ages)} (n={len(ages)}), "
                      f"time from pre-hold to within +16.67 ms for five draws {distribution(recovered)} ms "
                      f"({len(recovered)}/{len(holds)} confirmed within 2s)")


def summarize_receiver_schedule(blocks, frames):
    for name, start, end in blocks:
        rows = [frame for frame in frames if start <= frame.capture < end]
        if any(frame.recording == 1 for frame in rows):
            raise ValueError(f"screen recording was active during {name}")
        seconds = (end - start) / 1e9
        print(f"\n{name}: {seconds:.2f} s measured, {len(rows)} inputs ({len(rows) / seconds:.2f} fps)")
        for stage in ("receiver_read_elapsed_us", "decode_start_us", "decoded_us", "submit_us", "presented_us"):
            by_capture = {}
            for frame in rows:
                if stage in frame.times:
                    stamp = frame.times[stage]
                    by_capture[frame.capture] = min(stamp, by_capture.get(frame.capture, stamp))
            if stage == "presented_us" and not by_capture:
                print("  presented_us: unavailable (no positive Metal presentation reports)")
                continue
            stamps = sorted(by_capture.values())
            gaps = [(b - a) / 1000 for a, b in zip(stamps, stamps[1:])]
            unique = len(by_capture)
            print(f"  {stage}: {unique} unique ({unique / seconds:.2f} fps), "
                  f"interval ms {distribution(gaps)}, >=80 ms {sum(gap >= 80 for gap in gaps)}")
        for label, first, second in (
                ("Decode", "decode_start_us", "decoded_us"),
                ("Waiting for draw", "offered_us", "draw_start_us"),
                ("Drawable acquisition", "acquire_start_us", "acquired_us"),
                ("GPU execution", "gpu_start_us", "gpu_end_us"),
                ("Decode to presentation", "decoded_us", "presented_us")):
            durations = [(frame.times[second] - frame.times[first]) / 1000
                         for frame in rows if first in frame.times and second in frame.times
                         and frame.times[second] >= frame.times[first]]
            print(f"  {label} ms: {distribution(durations)} (n={len(durations)})")
        submitted = [frame for frame in rows if "submit_us" in frame.times]
        skipped = sum("skipped" in frame.times for frame in submitted)
        missing = sum(not {"presented_us", "skipped"}.intersection(frame.times) for frame in submitted)
        print("  Frames replaced before submission: "
              f"{sum('replaced_us' in frame.times and 'submit_us' not in frame.times for frame in rows)}. "
              f"Render failures: {sum('render_failed_us' in frame.times for frame in rows)}. "
              f"Zero-timestamp presentation callbacks: {skipped}. Missing callbacks: {missing}.")


def pooled(phases, rows, names, trim):
    """Aggregate each block's observations. Never measure a gap across two blocks."""
    groups = {stage: {"at sync": [], "near sync": [], "ordinary delta": []} for stage in STAGES}
    periods, sizes, stall_intervals = [], [], []
    recording = Counter()
    outcomes = Counter()
    for name in names:
        phase = next((p for p in phases if p.name == name), None)
        if phase is None or names.count(name) != 1:
            raise ValueError(f"unknown or duplicate pool phase {name!r}")
        frames = [f for f in rows if phase.start + trim * 1e9 <= f.capture < phase.end - trim * 1e9]
        keys = [f for f in frames if f.keyframe]
        periods.extend((b.capture - a.capture) / 1e6 for a, b in zip(keys, keys[1:]))
        sizes.extend(f.size / 1000 for f in keys)
        recording.update(str(f.recording) for f in frames if "submit_us" in f.times)
        outcomes["inputs"] += len(frames)
        outcomes["syncs"] += len(keys)
        for stage, cohorts in groups.items():
            outcomes[stage] += sum(stage in f.times for f in frames)
            classified, _ = gaps_by_keyframe(frames, stage)
            if stage == "host_write" and any(stage not in f.times for f in frames):
                raise ValueError("incomplete host write join, cannot pool host gaps")
            times = []
            for label, gaps in classified.items():
                cohort = "ordinary delta" if label == "other delta" else "near sync"
                cohorts[cohort].extend(d for d, _ in gaps)
                if label == "sync":
                    cohorts["at sync"].extend(d for d, _ in gaps)
                if stage == "presented_us":
                    times.extend(t for d, t in gaps if d >= 80)
            times.sort()
            stall_intervals.extend((b - a) / 1000 for a, b in zip(times, times[1:]))
    return groups, periods, sizes, stall_intervals, recording, outcomes


def print_pool(phases, rows, names, trim):
    groups, periods, sizes, stalls, recording, outcomes = pooled(phases, rows, names, trim)
    print(f"\nPool of phases {','.join(names)}. At sync is a subset of near sync. Near sync spans or ends at a keyframe, or ends within two inputs after one.")
    print(f"  Actual sync periods ms {distribution(periods)}; sync kB {distribution(sizes)}")
    print(f"  Recording states {dict(recording)}; outcomes {dict(outcomes)}")
    for stage, cohorts in groups.items():
        for cohort, values in cohorts.items():
            print(f"  {stage} {cohort}: gaps ms {distribution(values)}, "
                  f">=50ms {sum(d >= 50 for d in values)}/{len(values)}, "
                  f">=80ms {sum(d >= 80 for d in values)}/{len(values)}")
    print(f"  Time between >=80ms drawable gaps, within blocks only, ms {distribution(stalls)}")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("host", type=Path)
    p.add_argument("phone", type=Path)
    p.add_argument("--trim", type=float, default=2)
    p.add_argument("--schedule", action="store_true",
                   help="use the first file as an external workload schedule and report receiver stages")
    p.add_argument("--pool", action="append", default=[], metavar="PHASE,PHASE",
                   help="pool named blocks after checking their actual GOP and rate policy")
    p.add_argument("--off-sync-holds", action="store_true",
                   help="trace ordinary delta drawable gaps of at least 80 ms back to their source timestamps")
    args = p.parse_args()
    try:
        if args.schedule:
            if args.pool or args.off_sync_holds:
                p.error("--schedule uses receiver-only evidence")
            print("Timing in ms, nearest-rank p50/p95/p99/max. Presentation uses Metal drawable callbacks.")
            summarize_receiver_schedule(windows(args.host.read_text(), args.trim), read_phone(args.phone))
            return
        phases, pulled, written = read_host(args.host)
        rows = read_phone(args.phone)
        if not math.isfinite(args.trim) or args.trim < 0 or any(
                phase.end - phase.start <= 2e9 * args.trim for phase in phases):
            raise ValueError("invalid phase trim")
        print("Intervals and latencies in ms, nearest-rank p50/p95/p99/max. "
              "Drawable timing uses the device compositor timestamp.")
        for phase in phases:
            summarize(phase, rows, pulled, written, args.trim)
            if args.off_sync_holds:
                selected = [f for f in rows if phase.start + args.trim * 1e9 <= f.capture < phase.end - args.trim * 1e9]
                for hold in off_sync_holds(selected, pulled, written, 80):
                    print("  Off-sync hold: " + " ".join(
                        f"{key}={value:.2f}" if isinstance(value, float) else f"{key}={value}"
                        for key, value in hold.items()))
        for pool in args.pool:
            print_pool(phases, rows, pool.split(","), args.trim)
    except (OSError, ValueError, KeyError) as error:
        p.error(str(error))


if __name__ == "__main__":
    main()
