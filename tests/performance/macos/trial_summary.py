"""Join receiver_trial traces. Compare RUN directories in supplied order.

Times are p50/p95/p99/max ms. Only guarded source tags establish unique
pictures. Burst probes include replaced frames, using the drawable interval
spanning the probe, and exclude nearby syncs by input sequence only.
Use --pool for one endurance run, or two matching ABBA and BAAB trial
directories. It concatenates samples, never timestamps or percentiles.
The operator must keep the physical receiver, fixture and network fixed.
Use --events to inspect syncs and severe holds in individual windows.
"""
from argparse import ArgumentParser
from bisect import bisect_left
from collections import defaultdict
import json
from pathlib import Path
import re

from capture_matrix import live_summary, parse_producer, parse_tags
from gop_trial import distribution, drawable_recovery, read_events, read_host, read_phone, windows
from persistent_trial import validate_order
from keyframe_stages import elapsed, matches, report as paired_report, timings
from rate_matrix import checked_rows, fields

FILL = re.compile(r"filler trial frame_id=(\d+) block=(\d+) slot=(\d+) burst=(true|false) added=(\d+)")


def probes(lines, frames):
    """Check the actual intervention, including the unscored tail."""
    probes = {}
    count = 0
    for line in lines:
        if "filler trial " not in line:
            continue
        match = FILL.search(line)
        if not match or count >= len(frames):
            raise ValueError("unexpected filler record")
        fid, block, slot, burst, added = match.groups()
        i, j = divmod(count, 60)
        arm = "burst" if burst == "true" else "even"
        amount = (360000 if j == 30 else 0) if arm == "burst" else 6000
        if ((i, j, frames[count].capture, amount) != tuple(map(int, (block, slot, fid, added)))
                or frames[count].size <= amount
                or (j and probes[i] != arm)):
            raise ValueError("misaligned intervention or unexpected receiver frame size")
        probes[i] = arm
        count += 1
    if count and count != len(frames):
        raise ValueError("missing filler markers")
    return {frames[i * 60 + 30].capture: arm for i, arm in probes.items() if (i+1)*60 <= count}


def span_gaps(rows):
    last = None
    for index, f in enumerate(rows):
        if "presented_us" not in f.times:
            if not any(k in f.times for k in ("skipped", "replaced_us", "render_failed_us")):
                raise ValueError("missing render outcome")
            continue
        if last is not None:
            gap = (f.times["presented_us"] - rows[last].times["presented_us"]) / 1000
            if gap <= 0:
                raise ValueError("unordered drawable times")
            yield last + 1, index, gap
        last = index


class MotionPool:
    """Pool trimmed windows. Never measure a gap across a switch or idle block."""

    def __init__(self):
        self.samples = defaultdict(list)
        self.pairs = []
        self.tagged = {}
        self.unique = 0
        self.seconds = 0
        self.inputs = self.blocks = self.shown = self.size = self.unconfirmed = 0

    def add(self, rows, pulled, written, seconds, receipts=None):
        self.blocks += 1
        self.seconds += seconds
        self.inputs += len(rows)
        self.size += sum(r.size for r in rows)
        values = self.samples
        # Find controls inside this window only. Never match across an
        # encoder restart or carry a control from a previous workload.
        pairs = list(matches(rows))
        selected = {i: None for pair in pairs for i in pair}
        for index, (a, b) in enumerate(zip(rows, rows[1:]), 1):
            costs = timings(a, b, pulled, written)
            if index in selected:
                selected[index] = costs
            for name in ("read", "write_call", "decode", "offered_to_draw", "gpu", "source"):
                if costs[name] is not None:
                    values[name].append(costs[name])
                    if b.keyframe:
                        values["key_" + name].append(costs[name])
        for r in rows:
            encode = pulled[r.capture][1]
            if encode:
                values["key_encode" if r.keyframe else "delta_encode"].append(encode / 1000)
            if r.keyframe:
                values["key_kB"].append(r.size / 1000)
            t = r.times
            if "presented_us" in t:
                self.shown += 1
                if "gpu_end_us" in t:
                    values["gpu_end_to_present"].append(elapsed(t["gpu_end_us"], t["presented_us"]))
                until_drawable = elapsed(t.get("decode_start_us"), t["presented_us"])
                if until_drawable is None:
                    raise ValueError("missing decode start for shown frame")
                end, cost = written[r.capture]
                before_send = elapsed(r.capture // 1000, end - cost)
                # These two intervals cannot overlap. Do not add the QUIC
                # write time, which can overlap actual network delivery.
                lower = before_send + until_drawable
                values["capture_to_drawable_floor"].append(lower)
                if receipts:
                    # By the time the host received the result, decode had
                    # finished. Add the receiver's local post-decode duration
                    # for a conservative software bound, including the reverse
                    # path. Neither bound includes input, scan-out or optics.
                    done = receipts.get(r.capture)
                    if done is None or "decoded_us" not in t:
                        raise ValueError("missing or ambiguous decode receipt")
                    upper = (done - r.capture) / 1e6 + elapsed(t["decoded_us"], t["presented_us"])
                    if upper + 0.005 < lower:
                        raise ValueError("inconsistent causal bounds")
                    values["capture_to_drawable_ceiling"].append(upper)
        for first, last, gap in span_gaps(rows):
            values["drawable"].append(gap)
            for index in range(first, last+1):
                if index in selected:
                    selected[index]["drawable"] = gap
            if any(f.keyframe for f in rows[first:last+1]):
                values["sync_gap"].append(gap)
        self.pairs.extend((selected[i], selected[j]) for i, j in pairs)
        for _, added, recovery in drawable_recovery(rows):
            if added is not None:
                values["added_age"].append(added)
            if recovery is None:
                self.unconfirmed += 1
            else:
                values["recovery"].append(recovery)

    def report(self):
        tag_report = {}
        if self.tagged:
            if (len(self.tagged["tick_to_present_floor"]) != self.shown
                    or len(self.tagged["unique_present_gap"]) + self.blocks != self.unique):
                raise ValueError("incomplete pooled source-tag coverage")
            tag_report = dict(unique_presented=self.unique,
                              unique_presented_fps=round(self.unique / self.seconds, 2),
                              repeated=self.shown - self.unique,
                              tagged={name: dict(n=len(values), ms=distribution(values))
                                      for name, values in self.tagged.items()})
        return dict(blocks=self.blocks, seconds=round(self.seconds, 3), inputs=self.inputs,
                    sync_inputs=len(self.samples.get("key_kB", ())),
                    matched=paired_report(self.pairs),
                    presented=self.shown, drawable_fps=round(self.shown/self.seconds, 2),
                    mbps=round(self.size * 8 / self.seconds / 1e6, 2),
                    holds80=sum(g >= 80 for g in self.samples["drawable"]),
                    sync_holds80=sum(g >= 80 for g in self.samples["sync_gap"]),
                    unconfirmed_recovery=self.unconfirmed,
                    **tag_report,
                    **{name: distribution(values) for name, values in self.samples.items()})


def gap_events(rows, steps, handoffs, captures):
    """All inputs since the previous draw, including replacements.

    A maximum is a clue, not attribution. Different stages can overlap or
    peak on different inputs. No interpolation across idle/block boundaries.
    """
    for first, last, gap in span_gaps(rows):
        syncs = [r.sequence for r in rows[first:last+1] if r.keyframe]
        if gap < 80 and not syncs:
            continue
        left, right = rows[first-1].capture, rows[last].capture
        complete = None
        if captures:
            # Complete callbacks strictly between drawn frames, including
            # pictures superseded upstream of the media stream.
            lo, hi = bisect_left(captures, left), bisect_left(captures, right)
            if (lo >= hi or hi >= len(captures)
                    or captures[lo] != left or captures[hi] != right):
                raise ValueError("incomplete capture coverage across drawable interval")
            complete = hi - lo - 1
        peaks = {}
        for index in range(first, last+1):
            frame = rows[index]
            for name, value in {**steps[index], **handoffs.get(frame.capture, {})}.items():
                if value is None or name == "drawable":
                    continue
                if name not in peaks or value > peaks[name][0]:
                    peaks[name] = (value, frame.sequence)
        # Both marks use the receiver's media clock. A negative value means
        # decode overlapped the prior presentation. A positive wait can
        # include upstream or local scheduling, not just network transit.
        first_decode = rows[first].times.get("decode_start_us")
        prior = rows[first-1].times["presented_us"]
        # First observed output on the same media clock. Even a later
        # replacement was a candidate for the renderer. An input with no
        # decoded picture (e.g. reference repair) cannot end starvation.
        ready = min((r.times["decoded_us"] for r in rows[first:last+1]
                     if "decoded_us" in r.times), default=None)
        yield dict(first=rows[first].sequence, last=rows[last].sequence, sync=syncs,
                   next_decode_start_ms=None if first_decode is None else (first_decode - prior) / 1000,
                   first_decoded_ms=None if ready is None else (ready - prior) / 1000,
                   drawable_ms=round(gap, 3), between_complete=complete,
                   peak_and_input={k: (round(v, 3), seq) for k, (v, seq) in peaks.items()})


def block_report(rows, pulled, written, interventions, handoffs=None, captures=None):
    steps = [None] + [timings(a, b, pulled, written) for a, b in zip(rows, rows[1:])]
    gaps = []
    sync_holds = 0
    for start, end, gap in span_gaps(rows):
        gaps.append(gap)
        sync_holds += int(gap >= 80 and any(f.keyframe for f in rows[start:end+1]))
        for index in range(start, end + 1):
            steps[index]["drawable"] = gap
    if not gaps:
        raise ValueError("no presentation intervals")
    arms = defaultdict(list)
    excluded = 0
    for i, f in enumerate(rows):
        if f.capture not in interventions:
            continue
        if i < 5 or i+5 >= len(rows) or any(r.keyframe for r in rows[i-5:i+6]):
            excluded += 1
            continue
        arms[interventions[f.capture]].append(steps[i])

    def describe(group):
        metrics = ("source", "capture", "encode", "kB", "before_write_other", "write_call",
                   "enqueue", "read", "read_gap_growth", "decode", "offered_to_draw",
                   "acquire", "gpu", "submit_to_shown", "drawable")
        return dict(count=len(group), **{k: distribution([s[k] for s in group if s[k] is not None])
                                        for k in metrics})

    report = describe(steps[1:])
    holds = list(drawable_recovery(rows))
    report["added_age_ms"] = distribution([age for _, age, _ in holds if age is not None])
    report["recovery_ms"] = distribution([dt for _, _, dt in holds if dt is not None])
    report["unconfirmed_recovery"] = sum(dt is None for _, _, dt in holds)
    for name, key in (("key", True), ("delta", False)):
        subset = [step for f, step in zip(rows[1:], steps[1:]) if f.keyframe == key]
        if subset:
            report[name] = describe(subset)
    report.update(inputs=len(rows), presented=len(gaps)+1, drawable=distribution(gaps),
                  holds80=sum(g >= 80 for g in gaps), sync_holds80=sync_holds,
                  syncs=sum(f.keyframe for f in rows),
                  skipped=sum("skipped" in f.times for f in rows),
                  replaced=sum("replaced_us" in f.times for f in rows),
                  failed=sum("render_failed_us" in f.times for f in rows))
    if arms:
        report["probes"] = {arm: describe(group) for arm, group in arms.items()}
        report["excluded"] = excluded
    if handoffs is not None:
        report["events"] = list(gap_events(rows, steps, handoffs, captures))
    return report


def resources(run):
    """Whole-session process measurements, separate from trimmed motion intervals."""
    samples = defaultdict(list)
    # Interleave up to the native bounded admission count. Empty for
    # older traces. A lost pull record cannot be paired to another ID.
    pulls = {}
    with (run / "host.log").open() as f:
        for line in f:
            if "host network " in line:
                for field, name, divisor in (
                    ("cpu_one_core_millipercent", "host_one_core_pct", 1000),
                    ("resident_bytes", "host_mib", 2**20),
                    ("rtt_ms", "rtt_ms", 1),
                    ("remote_keyframe_requests_total", "keyframe_requests_total", 1),
                    ("max_sync_bytes", "interval_largest_sync_kb", 1000),
                    ("max_sync_write_us", "interval_slowest_sync_write_ms", 1000),
                ):
                    match = re.search(fr"\b{field}=(\d+(?:\.\d+)?)", line)
                    if match:
                        samples[name].append(float(match[1]) / divisor)
            elif "remote receiver statistics" in line:
                match = re.search(r"resident_bytes: Some\((\d+)\)", line)
                if match:
                    samples["receiver_mib"].append(int(match[1]) / 2**20)
            elif "host pulled encoded frame " in line and "pulled_ns=" in line:
                sample = fields(line)
                frame = int(sample["frame_id"])
                pull = int(sample["pulled_ns"])
                pulls[frame] = pull
                encode = int(sample["encode_us"])
                if encode and frame and pull >= frame:
                    # Includes any raw capture waiting before VT submission.
                    samples["capture_to_pull_less_encode_us"].append((pull-frame)//1000-encode)
            elif pulls and "host wrote media frame " in line:
                sample = fields(line)
                frame = int(sample["frame_id"])
                pull = pulls.pop(frame, None)
                if pull is not None and frame and "capture_to_write_start_us" in sample:
                    remaining = int(sample["capture_to_write_start_us"]) - (pull-frame)//1000
                    if remaining < 0:
                        raise ValueError("write predates capture worker pull")
                    samples["pull_to_write_start_us"].append(remaining)
            elif "host slow cursor tick " in line or "host slow handoff " in line:
                for k, v in fields(line).items():
                    if k in ("timer_late_us", "location_us", "pull_trace_us", "send_wait_us"):
                        samples["slow_" + k].append(int(v))
    env = run / "environment"
    if env.exists():
        samples["system_gpu_pct"] = [int(v) for v in re.findall(r"gpu_percent=(\d+)", env.read_text())]
    return {k: dict(n=len(v), first=round(v[0], 2), last=round(v[-1], 2),
                    distribution=distribution(v)) for k, v in samples.items() if v}


def receiver_hold(frames, ordinal=240):
    """A test-only receiver worker pause. Match by input ordinal, not by
    largest hold. Age growth uses elapsed intervals on the two clocks over
    at most two seconds, without subtracting their epochs.
    """
    if len(frames) < ordinal + 5:
        raise ValueError("incomplete receiver pause")
    fault = frames[ordinal - 1]
    start = fault.times.get("decode_start_us")
    resume = fault.times.get("decoded_us")
    if start is None or resume is None or not 295_000 <= resume-start <= 600_000:
        raise ValueError("missing or unexpected receiver pause")
    before = next((f for f in reversed(frames[:ordinal-1]) if "presented_us" in f.times), None)
    if not before:
        raise ValueError("no reference presentation")
    t0 = before.times["presented_us"]
    if not 0 < resume-t0 < 1_000_000:
        raise ValueError("unrelated stall before intervention")
    recovery = gap = None
    streak = stale = prior_inputs = 0
    previous = before.capture
    for f in frames[ordinal-1:]:
        if f.capture <= previous:
            raise ValueError("ambiguous replay during pause")
        previous = f.capture
        if f.capture - fault.capture < 300_000_000:
            prior_inputs += 1
        if "presented_us" not in f.times:
            continue
        t = f.times["presented_us"]
        if t-t0 > 2_000_000:
            break
        if gap is None:
            gap = (t-t0)/1000
        if (t-t0) - (f.capture-before.capture)/1000 <= 1_000_000/60:
            if not streak:
                first = t
            streak += 1
            if streak == 5:
                recovery = (first-resume)/1000
                break
        else:
            stale += 1
            streak = 0
    return dict(held_input_ms=(resume-start)/1000, gap_ms=gap,
                inputs_in_300ms_source_window=prior_inputs,
                stale_presentations=stale, after_held_decode_ms=recovery)


def geometry_times(source, start, end):
    trace = dict(l.split("=", 1) for l in source.splitlines()
                 if l.startswith(("updates_ns=", "geometry_ns=", "geometry_clock=", "trajectory=")))
    if trace.get("geometry_clock") not in ("timer", "display"):
        raise ValueError("missing geometry clock")
    row = dict(clock=trace["geometry_clock"])
    if "trajectory" in trace:
        row["trajectory"] = trace["trajectory"]
    updates = set()
    for name in ("updates", "geometry"):
        events = list(map(int, trace.get(name+"_ns", "").split(",")))
        if any(a >= b for a, b in zip(events, events[1:])):
            raise ValueError("unordered application updates")
        if name == "updates":
            updates = set(events)
        elif not set(events) <= updates:
            raise ValueError("unknown geometry change")
        scored = [t for t in events if start <= t < end]
        if len(scored) < 2:
            raise ValueError("insufficient observations")
        row[name] = len(scored)
        row[name+"_gap"] = distribution([(b-a)/1e6 for a,b in zip(scored,scored[1:])])
    return row


def document_times(source, tags, rows, start, end, written, receipts):
    """Guarded AppKit update to capture. A tag identifies the transaction,
    not what a viewer can read, and a superseded update is never a new draw.
    """
    trace = dict(l.split("=", 1) for l in source.splitlines()
                 if l.startswith(("updates_ns=", "document_clock=")))
    if trace.get("document_clock") not in ("timer", "display") or not trace.get("updates_ns"):
        raise ValueError("document timing trace incomplete")
    updates = list(map(int, trace["updates_ns"].split(",")))
    if len(updates) > 65535 or any(a >= b for a,b in zip(updates, updates[1:])):
        raise ValueError("invalid document clock")
    samples = defaultdict(list)
    seen, shown = set(), set()
    prev = 0
    selected = {}
    for fid, (tag, _, _) in tags.items():
        if start <= fid < end:
            if not prev <= tag <= len(updates) or not tag or updates[tag - 1] > fid:
                raise ValueError("invalid scroll marker")
            prev = tag
            selected[fid] = tag
            if tag not in seen:
                samples["update_to_capture"].append((fid - updates[tag - 1]) / 1e6)
                seen.add(tag)
    previous = None
    for frame in rows:
        t, fid = frame.times, frame.capture
        if fid not in selected:
            raise ValueError("missing scroll marker")
        tag = selected[fid]
        if tag in shown or "presented_us" not in t:
            continue
        shown.add(tag)
        if previous is not None:
            samples["gap"].append(elapsed(previous, t["presented_us"]))
        previous = t["presented_us"]
        write, cost = written[fid]
        samples["update_floor"].append((write - cost - updates[tag - 1]/1000) / 1000
                                       + elapsed(t["decode_start_us"], previous))
        if receipts:
            samples["update_ceiling"].append((receipts[fid] - updates[tag - 1]) / 1e6
                                             + elapsed(t["decoded_us"], previous))
    changes = [t for t in updates if start <= t < end]
    samples["app_interval"] = [(b-a) / 1e6 for a, b in zip(changes, changes[1:])]
    if not shown or not changes:
        raise ValueError("no document updates")
    return dict(clock=trace["document_clock"], mutations=len(changes), captured=len(seen),
                shown=len(shown), unique_fps=round(len(shown)*1e9/(end-start), 2),
                **{k: distribution(v) for k,v in samples.items()})


def pointer_times(source, start, end, enqueued):
    """Measure movement and host send timing only. Neither establishes visible cursor updates."""
    if not source.rstrip().endswith("pointer probe complete"):
        raise ValueError("interrupted pointer probe")

    def gaps(samples):
        if len(samples) < 2 or any(a >= b for a, b in zip(samples, samples[1:])):
            raise ValueError("incomplete or unordered pointer timing")
        return distribution([(b-a)/1e6 for a, b in zip(samples, samples[1:])])

    moves = [int(t) for t in re.findall(r"^motion_ns=(\d+)$", source, re.M) if start <= int(t) < end]
    result = dict(moves=len(moves), move_gap_ms=gaps(moves))
    if enqueued is not None:
        times = [t for t in enqueued if moves[0] <= t < end]
        result.update(enqueues=len(times), host_enqueue_gap_ms=gaps(times))
    return result


def summarize(run, trim=2, pools=None, events=False):
    blocks = windows(run.with_suffix(".log").read_text(), trim)
    frames = read_phone(run / "phone.csv")
    if any(f.recording == 1 for f in frames):
        raise ValueError("screen-recorded trial")
    with (run / "host.log").open() as log:
        _, _, pulled, written = read_events(log)
        log.seek(0)
        interventions = probes(log, frames)
        log.seek(0)
        receipts = {}
        handoffs = {} if events else None
        enqueued = None
        for line in log:
            if "capturing desktop display " in line and "separate_cursor=true" in line:
                enqueued = []
            if enqueued is not None and "host enqueued changed cursor " in line:
                enqueued.append(int(fields(line)["enqueued_ns"]))
            if events and "host slow handoff " in line:
                row = fields(line)
                handoffs[int(row["frame_id"])] = {
                    key: int(row[key+"_us"]) / 1000 for key in ("pull_trace", "send_wait")}
            if "host decoder receipt " in line:
                row = fields(line)
                fid = int(row["frame_id"])
                receipts[fid] = None if fid in receipts else int(row["receipt_ns"])
        log.seek(0)
        tags = parse_tags(log)
    captures = sorted(tags) if tags and events else None
    groups = [(i, item, None) for i, item in enumerate(blocks)]
    if (run / "start").exists():
        phases, _, _ = read_host(run / "host.log")
        with (run / "host.log").open() as log:
            settings = [fields(line) for line in log if "gop_trial configured " in line]
            log.seek(0)
            modes = [fields(line).get("realtime") for line in log
                     if "vt_schedule realtime=" in line and "verified=1" in line]
        validate_order(phases, settings, pulled)
        warmup = "0" if any(p.rate == "sparse" for p in phases) else "1"
        if modes != [warmup] + ["0" if p.rate in ("offline", "sparse") else "1" for p in phases]:
            raise ValueError("missing or inconsistent VT scheduling readback")
        if (len(blocks) != 1 or phases[0].start < blocks[0][1]
                or phases[-1].end > blocks[0][2]):
            raise ValueError("workload does not enclose the encoder comparison")
        # Exclude restart and warm-up, especially the ~180-input transition.
        groups = [(0, (blocks[0][0], p.start + 4_000_000_000, p.end - 1_000_000_000),
                   p.rate) for p in phases]
    results = []
    for i, (name, start, end), policy in groups:
        seconds = (end - start) / 1e9
        if name == "static":
            results.append(dict(work=name, seconds=seconds,
                                inputs=sum(start <= f.capture < end for f in frames)))
            continue
        if name == "pointer":
            pointer = pointer_times((run / "pointer.log").read_text(), start, end, enqueued)
            if enqueued is not None:
                # The video surface may remain static for this entire block.
                results.append(dict(work=name, seconds=seconds, pointer=pointer,
                                    inputs=sum(start <= f.capture < end for f in frames)))
                continue
        rows = checked_rows(frames, pulled, written, start, end)
        report = block_report(rows, pulled, written, interventions, handoffs, captures)
        pool = pools[(name, policy)] if pools is not None else None
        if pool is not None:
            pool.add(rows, pulled, written, seconds, receipts)
        if policy:
            report["policy"] = policy
        report.update(work=name, seconds=round(seconds, 3), drawable_fps=round(report["presented"]/seconds, 2),
                      mbps=round(sum(f.size for f in rows)*8 / seconds / 1e6, 2))
        if tags:
            complete = [fid for fid in tags if start <= fid < end]
            if not complete or any(f.capture not in tags for f in rows):
                raise ValueError("partial capture callback coverage")
            report["complete_callbacks"] = len(complete)
            report["complete_gap_ms"] = distribution([(b-a)/1e6 for a, b in zip(complete, complete[1:])])
        if name in ("movement", "resize"):
            source_log = run / f"{i}-{name}.log"
            if source_log.exists() and source_log.read_text().startswith("geometry_clock="):
                report["geometry"] = geometry_times(source_log.read_text(), start, end)
        if name == "pointer":
            report["pointer"] = pointer
        if name == "scroll":
            source_log = run / f"{i}-scroll.log"
            if source_log.exists() and source_log.read_text().startswith("document_clock="):
                report["document"] = document_times(source_log.read_text(), tags, rows, start, end,
                                                    written, receipts)
        if name == "tags" and tags:
            with (run / f"{i}-tags.log").open() as file:
                events = parse_producer(line for line in file if not line.startswith("source_mode="))
            report["tagged"] = live_summary(events, tags, frames, pulled, written, start, end,
                                            samples=pool.tagged if pool is not None else None, receipts=receipts)
            if pool is not None:
                pool.unique += report["tagged"]["unique_presented"]
        results.append(report)
    return results


def settings(run):
    topology = (run / "topology.log").read_text()
    mode = re.search(r"(\d+x\d+ at \d+ Hz, mirror=no)", topology)
    with (run / "host.log").open() as log:
        gates = [fields(line) for line in log if "macOS sender settings " in line]
        log.seek(0)
        targets = {int(fields(line)["target_bps"]) for line in log if "gop_trial configured " in line}
    if not mode or len(gates) != 1 or len(targets) != 1:
        raise ValueError("expected a single extended mode, capture setting and rate target")
    return mode[1], int(gates[0]["interval_percent"]), int(gates[0]["send_queue_capacity"]), targets.pop()


def check_matched(a, b):
    if (len(a) != 4 or len(b) != 4 or len({r["work"] for r in a+b}) != 1
            or any(not r.get("policy") for r in a+b)
            or any(x["policy"] == y["policy"] for x, y in zip(a, b))
            or len({"tagged" in r for r in a+b}) != 1
            or max(r["seconds"] for r in a+b) - min(r["seconds"] for r in a+b) > .25):
        raise ValueError("supply opposite encoder orders with matched workloads, timing and tags")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--trim", type=float, default=2)
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--pool", action="store_true", help="pool one run or a matched pair of opposite orders")
    options.add_argument("--events", action="store_true",
                         help="per sync or >=80 ms gap, show peak [value, input ordinal] in ms or decimal kB")
    args = parser.parse_args()
    pools = defaultdict(MotionPool) if args.pool else None
    if args.pool and len(args.runs) > 1:
        if len(args.runs) != 2 or settings(args.runs[0]) != settings(args.runs[1]):
            parser.error("pool two runs only with the same mode, timing, send capacity and rate")
    summaries = []
    for path in args.runs:
        blocks = summarize(path, args.trim, pools, events=args.events)
        summaries.append(blocks)
        if not args.pool:
            print(json.dumps({"run": path.name, "resources": resources(path), "blocks": blocks}, allow_nan=False))
    if args.pool:
        if len(summaries) == 2:
            check_matched(*summaries)
        if not pools:
            parser.error("no motion windows to pool")
        for (name, policy), pool in pools.items():
            print(json.dumps(dict(work=name, policy=policy, **pool.report()), allow_nan=False))
