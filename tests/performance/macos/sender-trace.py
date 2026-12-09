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
    labels = (START, STOP, PULL, WRITE, HANDLE, CAPTURE, NETWORK, REMOTE)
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
    ranks = (math.ceil(q * len(values)) - 1 for q in (0.50, 0.95, 0.99))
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
    for key, label in (("capture_dropped", "capture drop"), ("encoder_dropped", "encoder drop"),
                       ("native_queue_dropped", "native encoded queue drop"), ("send_drops", "send drop/skip")):
        deltas = [current[key] - previous[key] for previous, current in capture
                  if key in previous and key in current and current[key] >= previous[key]]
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
        print(f"  {label}, p50/p95/p99: payload kB {sizes}, QUIC write ms {writes}")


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
        written = [writes[frame_id] for frame_id in pulled if frame_id in writes]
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
            print(f"  {label}, p50/p95/p99: {quantiles(values)}")
        report_write_sizes(pulled, written)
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
        print(f"  Native/transport report counts: {report_context(capture, network)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("app_stderr", type=Path)
    parser.add_argument("workload", type=Path)
    parser.add_argument("--receiver-trace", type=Path)
    parser.add_argument("--trim", type=float, default=2, help="seconds to trim at each boundary (default: 2)")
    args = parser.parse_args()
    try:
        target, phases = read_workload(args.workload)
        if not math.isfinite(args.trim) or args.trim < 0 or any(end - start <= 2 * args.trim for _, start, end in phases):
            raise ValueError("trim must be nonnegative and leave time in every phase")
        events = read_trace(args.app_stderr)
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
