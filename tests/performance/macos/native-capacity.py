"""Isolate the Mac hardware encoder with prebuilt NV12 IOSurfaces, no capture or transport.

Build encoder-throughput.m first, then run
  python3 native-capacity.py PATH_TO_ENCODER NEW_DIRECTORY --frames 360

Each arm has its own process, 60 warmup slots and a default 60 Hz source timebase.
Unpaced measures drain capacity, paced skips missed raw slots before submission.
Neither measures unique desktop content, receiver presentation or image quality.
"""

import argparse
import csv
from pathlib import Path
import shlex
from statistics import median
import subprocess


NATIVE_BPS = 2732 * 2048 * 6
STANDARD = {
    "stock": {},
    "depth1": dict(depth=1),
    "depth6": dict(depth=6),
    "paced": dict(paced=True),
    "paced6": dict(paced=True, depth=6),
    "half": dict(bitrate=NATIVE_BPS // 2),
    # Hold bitrate fixed while testing neighboring macroblock-aligned widths.
    "width2720": dict(width=2720, bitrate=NATIVE_BPS),
    "width2752": dict(width=2752, bitrate=NATIVE_BPS),
    "lowlat": dict(rate="lowlat"),
    "speed": dict(rate="speed"),
    "hevc": dict(codec="hevc"),
    "ipad1536": dict(width=2048, height=1536),
    "hd1080": dict(width=1920, height=1080),
    "qhd1440": dict(width=2560, height=1440),
}
ARMS = {
    **STANDARD,
    "max60": dict(rate="max60"),
    "offline": dict(rate="offline"),
    "power-off": dict(rate="power-off"),
    "delay2": dict(rate="delay2"),
    "paced-max60": dict(paced=True, rate="max60"),
    "paced-offline": dict(paced=True, rate="offline"),
    "paced-delay2": dict(paced=True, rate="delay2"),
    "paced-lowlat": dict(paced=True, rate="lowlat"),
    "gop600": dict(gop=600),
    # Factorial using a 10 s maximum GOP. Keep bitrate and display target
    # unchanged, vary just the synthetic source PTS cadence and encoder hint.
    "pts30": dict(gop=600, source_hz=30),
    "hint30": dict(gop=600, expected_hz=30),
    "both30": dict(gop=600, source_hz=30, expected_hz=30),
    "nohint": dict(gop=600, expected_hz="omit"),
    "host": dict(paced=True, pts="host"),
    "host-hevc": dict(paced=True, pts="host", codec="hevc"),
    "host-hevc-offline": dict(paced=True, pts="host", codec="hevc", rate="offline"),
    "host-max60": dict(paced=True, pts="host", rate="max60"),
    "host-offline": dict(paced=True, pts="host", rate="offline"),
    "host-power-off": dict(paced=True, pts="host", rate="power-off"),
    "host-lowlat": dict(paced=True, pts="host", rate="lowlat"),
    "host4": dict(paced=True, pts="host", depth=4),
    "host5": dict(paced=True, pts="host", depth=5),
}


def command(args, trace, width=2732, height=2048, depth=3, bitrate=None,
            paced=False, rate="average", codec="h264", gop=60, source_hz=60,
            expected_hz=60, pts="fixed"):
    mode = ("paced" if paced else "unpaced") + ("-texture" if args.texture else "")
    return [str(args.encoder.resolve()), "--width", str(width), "--codec", codec,
            "--bitrate", str(bitrate or width * height * 6), "--source-hz", str(source_hz),
            "--expected-hz", str(expected_hz), "--pts", pts, str(height),
            str(depth), str(args.frames), mode, str(gop), rate, str(trace)]


def validate(trace, stdout, count):
    fields = dict(word.split("=", 1) for word in stdout.split())
    if fields["hardware"] != "true" and not (
        fields["rate"] == "lowlat" and fields["hardware"] == "required_readback_unavailable"
    ):
        raise ValueError("hardware activation rejected")
    with trace.open(newline="") as file:
        rows = [{k: int(v) for k, v in row.items()} for row in csv.DictReader(file)]
    if len(rows) != 60 + count or any(
        row["input_index"] != i or row["warmup"] != int(i < 60)
        or (row["start_ns"] and row["output_ns"] < row["start_ns"])
        or (not row["start_ns"] and (row["output_ns"] or row["bytes"]))
        for i, row in enumerate(rows)
    ):
        raise ValueError("incomplete or inconsistent access-unit trace")
    callbacks = [r["output_ns"] for r in rows if r["bytes"]]
    if any(b <= a for a, b in zip(callbacks, callbacks[1:])):
        raise ValueError("unexpected callback reordering in no-reorder run")
    trace_rows = rows
    rows = rows[60:]
    skipped = sum(not r["start_ns"] for r in rows)
    completed = sum(r["bytes"] > 0 for r in rows)
    if (not completed or int(fields["measured"]) != count
            or int(fields["completed"]) != completed
            or int(fields["source_skipped"]) != skipped
            or int(fields["peak_bytes"]) != max(r["bytes"] for r in rows)
            or int(fields["sync_samples"]) != sum(r["keyframe"] for r in rows if r["bytes"])
            or int(fields["skipped_full"]) + int(fields["skipped_late_only"]) != skipped
            or int(fields["encoder_dropped"]) != count - completed - skipped
            or int(fields["in_flight_peak"]) > int(fields["max_in_flight"])
            or (fields["mode"] == "unpaced" and skipped)):
        raise ValueError("summary does not match encoder trace or admission limit")
    return fields, trace_rows


def windows(label, trace):
    # A three-second mean can conceal a step change in service time.
    # Use 60 source slots per window, including skipped input slots.
    previous = None
    for offset in range(0, len(trace), 60):
        rows = trace[offset:offset + 60]
        outputs = [r for r in rows if r["bytes"]]
        gaps = []
        for r in outputs:
            if previous is not None:
                gaps.append(r["output_ns"] - previous)
            previous = r["output_ns"]
        latency = [r["output_ns"] - r["start_ns"] for r in outputs]
        yield dict(trial=label, first_slot=offset, warmup=int(not offset), slots=len(rows),
                   completed=len(outputs), skipped=sum(not r["start_ns"] for r in rows),
                   sync_samples=sum(r["keyframe"] for r in outputs),
                   gap_p50_ms=round(median(gaps) / 1e6, 3) if gaps else "",
                   latency_p50_ms=round(median(latency) / 1e6, 3) if latency else "")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("encoder", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--frames", type=int, default=360)
    parser.add_argument("--arms", nargs="+", choices=list(ARMS), default=list(STANDARD))
    parser.add_argument("--passes", type=int, choices=[1, 2, 4], default=2)
    parser.add_argument("--texture", action="store_true")
    parser.add_argument("--dry-run", action="store_true", help="only print commands")
    args = parser.parse_args()
    if not 120 <= args.frames <= 600 or len(set(args.arms)) != len(args.arms):
        parser.error("choose 120–600 measured slots and distinct arms")
    if not args.dry_run:
        if not args.encoder.is_file():
            parser.error("compile encoder-throughput.m before running the matrix")
        args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    results = []
    segments = []
    failed = []
    for i in range(args.passes):
        for name in (args.arms if i % 2 == 0 else reversed(args.arms)):
            label = f"{i+1}-{name}"
            trace = args.output / (label + ".csv")
            cmd = command(args, trace, **ARMS[name])
            if args.dry_run:
                print(shlex.join(cmd))
                continue
            with trace.with_suffix(".log").open("x") as log:
                try:
                    run = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=log, text=True,
                                         timeout=max(45, args.frames // 3), check=True)
                    log.write(run.stdout)
                    row, trace_rows = validate(trace, run.stdout, args.frames)
                    message = (label, "output/s", row["output_fps"], "skipped", row["source_skipped"],
                               "submit-to-callback mean/p50/p95/p99/max ms",
                               row["submit_to_callback_mean/p50/p95/p99/max_ms"])
                except (subprocess.SubprocessError, OSError, ValueError, TypeError, KeyError) as error:
                    print(error, file=log)
                    failed.append(label)
                    print(label, "failed, see log", flush=True)
                    continue
            results.append({"trial": label, **row})
            segments.extend(windows(label, trace_rows))
            print(*message, flush=True)
    if results:
        with (args.output / "summary.csv").open("x", newline="") as file:
            writer = csv.DictWriter(file, fieldnames=list(dict.fromkeys(k for r in results for k in r)))
            writer.writeheader()
            writer.writerows(results)
        with (args.output / "windows.csv").open("x", newline="") as file:
            writer = csv.DictWriter(file, fieldnames=list(segments[0]))
            writer.writeheader()
            writer.writerows(segments)
    if failed:
        raise SystemExit("Incomplete matrix: " + ", ".join(failed))


if __name__ == "__main__":
    main()
