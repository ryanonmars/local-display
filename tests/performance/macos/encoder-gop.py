"""Compare hardware H.264 callback pacing and access-unit sizes by GOP.

Example: python3 encoder-gop.py PATH_TO_ENCODER NEW_OUTPUT_DIRECTORY
Build encoder-throughput.m using the command at the top of that file first.
Only synthetic frames enter the encoder. Traces contain timing and sizes.
"""

import argparse
import csv
import math
from pathlib import Path
import subprocess


def distribution(values):
    if not values:
        return "unavailable"
    values = sorted(values)
    return "/".join(f"{values[math.ceil(len(values) * p) - 1]:.2f}"
                    for p in (0.50, 0.95, 0.99, 1))


def summarize(path):
    with path.open(newline="") as source:
        rows = [{k: int(v) for k, v in row.items()} for row in csv.DictReader(source)]
    # Include warmup when locating the preceding callback. Exclude its own
    # samples from all measurements. Use output order even if inputs skipped.
    delivered = sorted((r for r in rows if r["bytes"]), key=lambda r: r["output_ns"])
    sync_times = [r["output_ns"] for r in delivered if r["keyframe"] and not r["warmup"]]
    periods = [(b - a) / 1e6 for a, b in zip(sync_times, sync_times[1:])]
    # Input rows retain even skipped 60 Hz source slots, preserving the PTS
    # duration of each six-slot window when the encoder falls behind.
    sizes = [r["bytes"] for r in rows if not r["warmup"]]
    peak_100ms = max(sum(sizes[i:i + 6]) for i in range(len(sizes) - 5))
    print(f"{path.stem} measured_sync={len(sync_times)} keyframe_period_ms={distribution(periods)} "
          f"max_100ms_kB={peak_100ms / 1000:.2f}")
    for sync, label in ((1, "key"), (0, "delta")):
        pairs = [(prev, r) for prev, r in zip(delivered, delivered[1:])
                 if not r["warmup"] and r["keyframe"] == sync]
        gaps = [(r["output_ns"] - p["output_ns"]) / 1e6 for p, r in pairs]
        ages = [(r["output_ns"] - r["start_ns"]) / 1e6 for _, r in pairs]
        sizes = [r["bytes"] / 1000 for _, r in pairs]
        print(f"  {label} n={len(pairs)} size_kB={distribution(sizes)} "
              f"encoder_latency_ms={distribution(ages)} callback_gap_ms={distribution(gaps)} "
              f"gaps_ge_50ms={sum(g >= 50 for g in gaps)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("encoder", type=Path)
    parser.add_argument("output", type=Path, help="new directory for logs and traces")
    parser.add_argument("--height", type=int, choices=[720, 1080, 1440], default=1440)
    parser.add_argument("--frames", type=int, default=600)
    parser.add_argument("--texture", action="store_true",
                        help="use a detailed stationary texture behind the moving strips")
    args = parser.parse_args()
    if not 240 <= args.frames <= 3600:
        parser.error("measure between 240 and 3600 frames per trial")
    args.output.mkdir(parents=True, exist_ok=False)
    pacing = "paced-texture" if args.texture else "paced"
    matrix = [(60, "average"), (120, "average"), (120, "cap100ms"), (60, "cap100ms")]
    print("Distributions use p50/p95/p99/max; callback times are local to the Mac.")
    for repeat, order in enumerate((matrix, matrix[::-1]), 1):
        for gop, rate in order:
            prefix = args.output / f"{repeat}-{gop}-{rate}"
            trace = prefix.with_suffix(".csv")
            with prefix.with_suffix(".log").open("x") as out:
                subprocess.run([args.encoder.resolve(), str(args.height), "3", str(args.frames),
                                pacing, str(gop), rate, trace], stdout=out, check=True)
            summarize(trace)


if __name__ == "__main__":
    main()
