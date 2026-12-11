"""Summarize a macOS sender trace around recorded desktop workload phases.

Usage: python3 tests/performance/macos/sender-trace.py APP_STDERR WORKLOAD \
           [--receiver-trace RECEIVER_STDERR] [--trim SECONDS]

Turn on TRACE for the host session and shared receiver, and save the output of
desktop-workload.swift as WORKLOAD. The app log may contain successive sessions.
By default, exclude two seconds at each phase boundary from frame statistics.
If capture ends early, report the remaining sampled time as a partial phase.
Periodic statistics use complete report windows inside the original phase and
mark remote summaries by host receipt time. No host/receiver clock subtraction
is used. Include the receiver log for per-frame arrival and handling intervals.
"""

import argparse
from bisect import bisect_left
from dataclasses import dataclass
from datetime import datetime, timezone
import math
from pathlib import Path
import re


LOG_LINE = re.compile(r"(\S+)\s+(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+\S+: (.*)")
FIELD = re.compile(r"\b([a-z_][a-z_0-9]*)(?:=|:\s+)(?:Some\()?(-?\d+(?:\.\d+)?)")
KEYFRAME = re.compile(r"\bkeyframe=(true|false)\b")
PRESENTATION = re.compile(r"\bpresentation:\s+(\w+)")
PRESENTATION_LABELS = {"SceneSubmitted": "scene submitted", "DxgiAccepted": "DXGI accepted"}
START = "capturing desktop display"
STOP = "capture and display lease released"
PULL = "host pulled encoded frame"
WRITE = "host wrote media frame"
HANDLE = "receiver handled media frame"
CAPTURE = "host performance"
NETWORK = "host network"
REMOTE = "remote receiver statistics"
CURSOR = "host enqueued changed cursor"


@dataclass
class Event:
    when: float
    name: str
    values: dict


def timestamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def fields(message):
    values = {}
    for key, value in FIELD.findall(message):
        values.setdefault(key, float(value) if "." in value else int(value))
    if keyframe := KEYFRAME.search(message):
        values["keyframe"] = keyframe[1] == "true"
    if presentation := PRESENTATION.search(message):
        values["presentation"] = PRESENTATION_LABELS.get(presentation[1], presentation[1])
    return values


def read_trace(path):
    labels = (START, STOP, PULL, WRITE, HANDLE, CAPTURE, NETWORK, REMOTE, CURSOR)
    events = []
    with path.open(errors="replace") as log:
        for line in log:
            match = LOG_LINE.match(line)
            if not match:
                continue
            time, message = match.groups()
            for label in labels:
                if message.startswith(label + " "):
                    events.append(Event(timestamp(time), label, fields(message)))
                    break
    return events


def read_workload(path):
    target = None
    markers = []
    for line in path.read_text().splitlines():
        if not line.strip():
            continue
        time, _, message = line.partition(" ")
        if message.startswith("workload "):
            target = fields(message).get("target")
        elif message.startswith("phase="):
            markers.append((message.removeprefix("phase=").split()[0], timestamp(time)))
        elif message == "complete":
            markers.append(("complete", timestamp(time)))
    if target is None or len(markers) < 2 or markers[-1][0] != "complete":
        raise ValueError("workload must have a target display, phase markers and a completion marker")
    phases = [(name, start, end) for (name, start), (_, end) in zip(markers, markers[1:])]
    if any(end <= start for _, start, end in phases):
        raise ValueError("workload phase markers must be in time order")
    return target, phases


def select_session(events, target, phases):
    window_start, window_end = phases[0][1], phases[-1][2]
    starts = [event for event in events if event.name == START]
    starts = [event for event in starts if event.when <= window_start]
    if not starts or starts[-1].values.get("display_id") != target:
        raise ValueError(f"no capture of workload display {target} active at the first phase")
    start = starts[-1]
    for event in events:
        if not start.when < event.when < window_end:
            continue
        if event.name == START or (event.name == STOP and event.values.get("display_id") == target):
            window_end = event.when
            break
    if window_end <= window_start:
        raise ValueError(f"capture of workload display {target} ended before the first phase")
    return start, window_end, [event for event in events if start.when <= event.when < window_end]


def quantiles(values):
    values = sorted(values)
    if not values:
        return "unavailable"
    ranks = (math.ceil(q * len(values)) - 1 for q in (0.50, 0.95, 0.99, 1.0))
    return "/".join(f"{values[rank]:.2f}" for rank in ranks) + f" (n={len(values)})"


def intervals(values, per_millisecond):
    return [(end - start) / per_millisecond for start, end in zip(values, values[1:]) if end > start]


def frame_events(events, name):
    return {event.values["frame_id"]: event for event in events
            if event.name == name and event.values.get("frame_id", 0) > 0}


def receiver_intervals(events, frame_ids, name, clock_field, log_clock=True):
    matched = [event for frame_id, event in events.items() if frame_id in frame_ids]
    times = [event.values[clock_field] for event in matched if clock_field in event.values]
    if times or not log_clock:
        return f"{name} (receiver monotonic ms)", intervals(times, 1000)
    return f"{name} (receiver log-clock ms)", intervals([event.when for event in matched], 0.001)


def windows(events, name, start, end):
    reports = [event for event in events if event.name == name]
    return [(previous.values, current.values) for previous, current in zip(reports, reports[1:])
            if start <= previous.when < current.when <= end]


def report_values(report_windows, metrics):
    readings = []
    for key, label, scale in metrics:
        values = [current[key] * scale for _, current in report_windows if key in current]
        if values:
            readings.append(f"{label} " + "/".join(f"{value:.2f}" for value in values))
    return ", ".join(readings) or "unavailable"


def report_context(capture, network):
    readings = []
    for report_windows, key, label in (
            (capture, "capture_dropped", "capture drop"),
            (capture, "encoder_dropped", "encoder drop"),
            (capture, "native_queue_dropped", "native encoded queue drop"),
            (capture, "send_drops", "send drop/skip"),
            (capture, "native_force_keyframe_submissions_total", "forced encoder submissions"),
            (capture, "native_output_queue_full_events_total", "native output overflows"),
            (capture, "native_output_dependency_skips_total", "native dependency skips"),
            (capture, "preencode_replaced_total", "raw frames superseded before encode"),
            (capture, "sender_queue_full_waits_total", "sender queue waits"),
            (capture, "recovery_replays_total", "static recovery submissions"),
            (capture, "send_queue_full_drops_total", "full sender queue drops"),
            (capture, "send_dependency_skips_total", "sender dependency skips"),
            (network, "remote_keyframe_requests_total", "receiver keyframe requests")):
        deltas = [b[key] - a[key] for a, b in report_windows if key in a and key in b and b[key] >= a[key]]
        if deltas:
            readings.append(f"{label} {sum(deltas)}")
    for report_windows, key, label in ((capture, "sc_complete_pts_gaps_over_24_ms", "complete PTS gaps >24 ms"),
                                        (network, "path_lost_packets", "QUIC path packets lost")):
        values = [current[key] for _, current in report_windows if key in current]
        if values:
            readings.append(f"{label} {sum(values)}")
    return ", ".join(readings) or "unavailable"


def frame_values(frames, key, require_positive=False):
    return [frame.values[key] / 1000 for frame in frames
            if key in frame.values and (not require_positive or frame.values[key] > 0)]


def report_write_sizes(pulled, written):
    for keyframe, label in ((True, "Keyframes"), (False, "Delta frames")):
        frames = [frame for frame in written if pulled[frame.values["frame_id"]].values.get("keyframe") is keyframe]
        if not frames:
            continue
        sizes = quantiles(frame_values(frames, "media_bytes"))
        writes = quantiles(frame_values(frames, "quic_write_us"))
        print(f"  {label}, p50/p95/p99/max: payload kB {sizes}, QUIC write ms {writes}")


@dataclass
class WriteGap:
    endpoint: str
    gap_ms: float
    source_gap_ms: float | None
    encode_ms: float | None
    write_ms: float


def keyframe_write_gaps(session, start, end):
    """Join pull metadata to adjacent completed writes inside one workload phase.

    Keep missing/repeated IDs in the sequence as boundaries. Bridging them
    could create a spurious stall or shift the apparent keyframe association.
    """
    pulls = {}
    for event in session:
        if event.name == PULL and (fid := event.values.get("frame_id", 0)) > 0:
            pulls[fid] = event.values if fid not in pulls else None
    previous = None
    last_sync_pts = None
    sync_intervals = []
    gaps = []
    skipped = 0
    for event in session:
        if event.name != WRITE or not start <= event.when < end:
            continue
        w = event.values
        fid = w.get("frame_id")
        p = pulls.get(fid)
        if not p or "keyframe" not in p or not {"capture_to_write_start_us", "quic_write_us"} <= w.keys():
            previous = last_sync_pts = None
            skipped += 1
            continue
        # Both terms are measured locally. No receiver clock or log-flush timestamp.
        finish = fid + 1000 * (w["capture_to_write_start_us"] + w["quic_write_us"])
        pts = p.get("source_pts_ns", 0)
        if previous is not None:
            old_finish, old_sync, old_pts = previous
            if finish > old_finish:
                endpoint = "keyframe" if p["keyframe"] else ("following delta" if old_sync else "other delta")
                gaps.append(WriteGap(endpoint, (finish - old_finish) / 1e6,
                                     (pts - old_pts) / 1e6 if pts > old_pts > 0 else None,
                                     p["encode_us"] / 1000 if "encode_us" in p else None,
                                     w["quic_write_us"] / 1000))
            else:
                skipped += 1
                last_sync_pts = None
        if p["keyframe"]:
            if last_sync_pts is not None and pts > last_sync_pts:
                sync_intervals.append((pts - last_sync_pts) / 1e6)
            last_sync_pts = pts or None
        previous = finish, p["keyframe"], pts
    return gaps, sync_intervals, skipped


def report_keyframe_gaps(session, start, end):
    gaps, periods, skipped = keyframe_write_gaps(session, start, end)
    print(f"  Written keyframe source PTS intervals (ms), p50/p95/p99/max: {quantiles(periods)}")
    print(f"  Adjacent writes classified by ending frame (host monotonic ms; "
          f"{skipped} missing/ambiguous/nonmonotonic samples)")
    for endpoint in ("keyframe", "following delta", "other delta"):
        rows = [g for g in gaps if g.endpoint == endpoint]
        if not rows:
            continue
        durations = [g.gap_ms for g in rows]
        print(f"    {endpoint}: write gap p50/p95/p99/max {quantiles(durations)}; "
              f">=50 ms {sum(v >= 50 for v in durations)}/{len(rows)}, "
              f">=80 ms {sum(v >= 80 for v in durations)}/{len(rows)}")
        print(f"      Written source PTS gap {quantiles([g.source_gap_ms for g in rows if g.source_gap_ms is not None])}, "
              f"encode latency {quantiles([g.encode_ms for g in rows if g.encode_ms is not None])}, "
              f"QUIC write duration {quantiles([g.write_ms for g in rows])}")


def write_freshness(written, threshold_ms=50):
    """Age of the last written frame on the host clock during adjacent writes.

    Zero-order hold from one completed write to the next. The first and last
    partial intervals have unknown coverage and are excluded.
    """
    peaks = []
    stale_ms = 0.0
    observed_ms = 0.0
    worst = None
    previous = None
    for event in written:
        v = event.values
        if not {"frame_id", "capture_to_write_start_us", "quic_write_us"} <= v.keys():
            previous = None
            continue
        captured = v["frame_id"] / 1_000_000
        age = (v["capture_to_write_start_us"] + v["quic_write_us"]) / 1000
        finish = captured + age
        if previous is not None:
            old_capture, old_finish = previous
            gap = finish - old_finish
            if gap > 0 and captured > old_capture:
                peak = finish - old_capture
                peaks.append(peak)
                observed_ms += gap
                stale_ms += min(gap, max(0, peak - threshold_ms))
                if worst is None or gap > worst[0]:
                    worst = (gap, captured - old_capture, age, v["quic_write_us"] / 1000,
                             v["frame_id"])
        previous = (captured, finish)
    return peaks, stale_ms, observed_ms, worst


def report_freshness(written):
    peaks, stale, observed, worst = write_freshness(written)
    if worst is None:
        return
    gap, callbacks, age, write, frame_id = worst
    print(f"  Previous frame age immediately before next host write (ms), p50/p95/p99/max: "
          f"{quantiles(peaks)}")
    print(f"  Last written frame older than 50 ms: {100 * stale / observed:.1f}% "
          f"of {observed / 1000:.2f} observed seconds")
    print(f"  Longest host write gap {gap:.2f} ms: callback gap between the two written "
          f"frames {callbacks:.2f} ms, arriving frame age {age:.2f} ms, "
          f"of which QUIC write {write:.2f} ms (frame {frame_id})")


def summarize(session, receiver, phases, capture_end, trim):
    writes = frame_events(session, WRITE)
    handled = frame_events(receiver, HANDLE)
    for name, start, phase_end in phases:
        end = min(phase_end, capture_end)
        inner_start, inner_end = start + trim, end - trim
        elapsed = inner_end - inner_start
        if end < phase_end and elapsed <= 0:
            print(f"\n{name} (capture ended before a trimmed sample was available)")
            continue
        pulled = frame_events([event for event in session if inner_start <= event.when < inner_end], PULL)
        written = [event for frame_id, event in writes.items() if frame_id in pulled]
        written_ids = {event.values["frame_id"] for event in written}
        capture = windows(session, CAPTURE, start, end)
        network = windows(session, NETWORK, start, end)
        remote = windows(session, REMOTE, start, end)
        write_finishes = [(event.values["capture_to_write_start_us"] + event.values["quic_write_us"]) / 1000
                          for event in written if {"capture_to_write_start_us", "quic_write_us"} <= event.values.keys()]
        partial = ", partial capture" if end < phase_end else ""
        print(f"\n{name} ({elapsed:.2f} s after trimming{partial})")
        print(f"  Frame trace: {len(pulled)} pulled ({len(pulled) / elapsed:.2f} FPS), "
              f"{len(written)} matched QUIC writes ({len(written) / elapsed:.2f} FPS)")
        source_pts = [event.values["source_pts_ns"] for event in pulled.values()
                      if event.values.get("source_pts_ns", 0) > 0]
        distributions = [
            ("Pulled ScreenCaptureKit source PTS gap (ms)", intervals(source_pts, 1_000_000)),
            ("Pulled capture callback ID gap (ms)", intervals(list(pulled), 1_000_000)),
            ("QUIC write completion gap (host log-clock ms)", intervals([event.when for event in written], 0.001)),
            ("ScreenCaptureKit delivery (nonzero samples, ms)", frame_values(pulled.values(), "sc_delivery_us", True)),
            ("Encoder submit-to-output (ms)", frame_values(pulled.values(), "encode_us", True)),
            ("QUIC write duration (ms)", frame_values(written, "quic_write_us")),
            ("Capture callback to QUIC write start (ms)", frame_values(written, "capture_to_write_start_us")),
            ("Capture callback to QUIC write completion (ms)", write_finishes),
            receiver_intervals(handled, written_ids, "Receiver read gap",
                               "media_read_elapsed_us", log_clock=False),
            receiver_intervals(handled, written_ids, "Receiver handling completion gap",
                               "media_handled_elapsed_us"),
        ]
        for label, values in distributions:
            print(f"  {label}, p50/p95/p99/max: {quantiles(values)}")
        report_freshness(written)
        report_write_sizes(pulled, written)
        report_keyframe_gaps(session, inner_start, inner_end)
        capture_rates = report_values(capture, (("capture_fps", "captured", 1), ("encoder_input_fps", "encode input", 1),
                                                ("encode_fps", "encode output", 1), ("sc_idle_fps", "SC idle", 1),
                                                ("sc_other_fps", "SC other", 1)))
        capture_details = report_values(capture, (("sc_complete_pts_gap_us", "complete PTS mean gap ms", 0.001),
                                                  ("encoder_queue_depth", "encode queue", 1),
                                                  ("native_queue_depth", "native encoded queue", 1),
                                                  ("send_queue_depth", "send queue", 1)))
        network_rates = report_values(network, (("transmitted_fps", "transmitted FPS", 1), ("video_mbps", "video Mbps", 1),
                                                ("rtt_ms", "RTT ms", 1)))
        presentation = "/".join(dict.fromkeys(current.get("presentation", "presentation metric")
                                               for _, current in remote))
        remote_rates = report_values(remote, (("received_millifps", "received", 0.001),
                                              ("decoded_millifps", "decoded", 0.001),
                                              ("presented_millifps", presentation, 0.001)))
        print(f"  Native report rates ({len(capture)} windows, FPS): {capture_rates}")
        print(f"  Native report context: {capture_details}")
        print(f"  Network report rates ({len(network)} windows): {network_rates}")
        print(f"  Remote report rates ({len(remote)} windows by receipt time, FPS): {remote_rates}")
        host_resources = report_values(network, (("cpu_one_core_millipercent", "one-core CPU %", 0.001),
                                                 ("resident_bytes", "resident MiB", 1 / 2**20)))
        receiver_resources = report_values(remote, (("decode_us", "mean decode ms", 0.001),
                                                    ("resident_bytes", "resident MiB", 1 / 2**20)))
        print(f"  Host resources: {host_resources}. Receiver: {receiver_resources}")
        print(f"  Native/transport report counts: {report_context(capture, network)}")


def read_cursor_samples(path):
    # The observer uses the same CM host clock as frame IDs. The pointer
    # coordinates and cursor images never enter the trace.
    samples = []
    for line in path.read_text().splitlines():
        match = re.fullmatch(r"motion_ns=(\d+)", line)
        if not match:
            raise ValueError("invalid cursor observer trace")
        samples.append(int(match[1]))
    if len(samples) < 2 or any(b <= a for a, b in zip(samples, samples[1:])):
        raise ValueError("need at least two increasing pointer-change samples")
    return samples


def report_cursor(samples, events):
    # Match the first sample to a single lease. Frame IDs are
    # host-clock values, allowing the observer to be used without wall time.
    starts = [i for i, event in enumerate(events) if event.name == START]
    captures = []
    for start, end in zip(starts, starts[1:] + [len(events)]):
        session = events[start:end]
        stop = next((i for i, event in enumerate(session) if event.name == STOP), len(session))
        frames = frame_events(session[:stop], WRITE)
        captures = sorted(frames)
        enqueues = sorted(e.values["enqueued_ns"] for e in session[:stop]
                          if e.name == CURSOR and "enqueued_ns" in e.values)
        clocks = captures + enqueues
        if clocks and min(clocks) <= samples[0] <= max(clocks):
            break
    else:
        raise ValueError("no host lease covering the observer interval")
    estimates = []
    capture_waits = []
    for sample in samples:
        index = bisect_left(captures, sample)
        if index == len(captures):
            continue
        capture = captures[index]
        v = frames[capture].values
        if {"capture_to_write_start_us", "quic_write_us"} <= v.keys():
            capture_waits.append((capture - sample) / 1e6)
            estimates.append(capture_waits[-1] +
                             (v["capture_to_write_start_us"] + v["quic_write_us"]) / 1000)
    during = [t for t in captures if samples[0] <= t <= samples[-1]]
    print(f"\nCursor-only observer: {len(samples)} position changes in "
          f"{(samples[-1] - samples[0]) / 1e9:.2f} s, {len(during)} written frame IDs in span")
    print(f"  Observed pointer-change gap (ms), p50/p95/p99/max: {quantiles(intervals(samples, 1e6))}")
    if enqueues:
        # The two independent samplers deliberately log no coordinates. A change
        # may already have been enqueued when the observer samples the same point.
        # This is a temporal association, never an event-matched cursor latency.
        next_sends = [enqueues[i] - t for t in samples
                      if (i := bisect_left(enqueues, t)) < len(enqueues)]
        in_span = [t for t in enqueues if samples[0] <= t <= samples[-1]]
        print(f"  Changed positions enqueued in span: {len(in_span)}")
        print(f"  Changed-position enqueue gaps (ms), p50/p95/p99/max: "
              f"{quantiles(intervals(in_span, 1e6))}")
        print(f"  Observer change to next changed-position enqueue (ms), p50/p95/p99/max: "
              f"{quantiles([delta / 1e6 for delta in next_sends])}, "
              f"unmatched {len(samples) - len(next_sends)}")
    print(f"  Change to write of next frame with a later capture callback (ms), p50/p95/p99/max: "
          f"{quantiles(estimates)}, unmatched {len(samples) - len(estimates)}")
    print(f"  Change to next capture callback among written frames (ms): {quantiles(capture_waits)}")
    matched = [frames[t] for t in during]
    report_freshness(matched)
    pulls = frame_events(session[:stop], PULL)
    report_write_sizes(pulls, [event for event in matched if event.values["frame_id"] in pulls])
    print("  Temporal association only. Cursor pixel inclusion and screen presentation are unmeasured.")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("app_stderr", type=Path)
    parser.add_argument("workload", type=Path, nargs="?")
    parser.add_argument("--receiver-trace", type=Path)
    parser.add_argument("--cursor-trace", type=Path, help="optional cursor-motion.swift output from the same host session")
    parser.add_argument("--trim", type=float, default=2, help="seconds to trim at each boundary (default: 2)")
    args = parser.parse_args()
    try:
        events = read_trace(args.app_stderr)
        if args.cursor_trace:
            report_cursor(read_cursor_samples(args.cursor_trace), events)
        if args.workload is None:
            if not args.cursor_trace:
                raise ValueError("supply a workload file or --cursor-trace")
            return
        target, phases = read_workload(args.workload)
        if not math.isfinite(args.trim) or args.trim < 0 or any(end - start <= 2 * args.trim for _, start, end in phases):
            raise ValueError("trim must be nonnegative and leave time in every phase")
        begin, capture_end, session = select_session(events, target, phases)
        receiver = read_trace(args.receiver_trace) if args.receiver_trace else events
    except (OSError, ValueError) as error:
        parser.error(str(error))
    mode = begin.values
    started = datetime.fromtimestamp(begin.when, tz=timezone.utc).isoformat()
    print(f"Display {target}, {mode.get('width', '?')}×{mode.get('height', '?')}, "
          f"{mode.get('refresh_millihertz', 0) / 1000:g} Hz requested, capture started {started}")
    print(f"Frame statistics trim {args.trim:g} s per boundary. Callback ID gaps sample pulled frames only.")
    print("QUIC write completion measures the sender's write, without waiting for receiver delivery.")
    summarize(session, receiver, phases, capture_end, args.trim)


if __name__ == "__main__":
    main()
