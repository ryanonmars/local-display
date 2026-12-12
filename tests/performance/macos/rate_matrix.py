"""Write a CSV row per complete physical workload/encoder arm under RUN_DIR.

Each row trims two seconds at either end. Frame timings stay on their own clocks.
Host CPU and capture FPS use only full consecutive report windows inside the
trimmed interval. Receiver RSS uses the receiver session clock. Missing fields
are blank. Peak rates are rolling complete-frame payload rates, not packet rates.
Incomplete arms are enumerated on stderr.
"""
import argparse
import csv
from collections import deque
from datetime import datetime
import math
from pathlib import Path
import re
import statistics
import sys

import gop_trial as trial


def pct(values, q):
    if not values:
        return None
    xs = sorted(values)
    return xs[math.ceil(len(xs) * q) - 1]


def describe(report, label, values):
    for q in (50, 95, 99, 100):
        report[f"{label}_{'max' if q == 100 else f'p{q}'}"] = pct(values, q / 100)


def peak_bps(rows, window_us):
    """Largest complete-frame total in a full trailing half-open receiver window."""
    recent = deque()
    total = 0
    peak = None
    first = rows[0].times["receiver_read_elapsed_us"]
    previous = first
    for f in rows:
        at = f.times["receiver_read_elapsed_us"]
        if at < previous:
            raise ValueError("receiver read clock went backwards")
        previous = at
        while recent and recent[0][0] <= at - window_us:
            total -= recent.popleft()[1]
        total += f.size
        recent.append((at, f.size))
        if at - first >= window_us:
            peak = max(peak or 0, total)
    return peak * 8_000_000 / window_us if peak is not None else None


def stamp(line):
    return datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp()


def scoped_samples(samples, start, end):
    """A sample estimates the interval since its predecessor of the same kind."""
    return [fields for (a, _), (b, fields) in zip(samples, samples[1:]) if start <= a < b <= end]


def fields(line):
    return dict(re.findall(r"(\w+)=([^ ,]+)", line))


def checked_rows(frames, pulled, written, start, end):
    rows = [f for f in frames if start <= f.capture < end]
    if not rows or frames[0].capture > start or frames[-1].capture < end:
        raise ValueError("receiver trace does not cover trimmed phase")
    if any(b.sequence != a.sequence + 1 for a, b in zip(rows, rows[1:])):
        raise ValueError("incomplete receiver input sequence within phase")
    captures = {f.capture for f in rows}
    if len(captures) != len(rows) or captures != {fid for fid in written if start <= fid < end}:
        raise ValueError("duplicate or unmatched host writes/phone frames")
    for f in rows:
        p = pulled.get(f.capture)
        if not p or not written.get(f.capture) or p[0] != f.keyframe:
            raise ValueError("missing, ambiguous or inconsistent encoder/write join")
        f.times["host_write"] = written[f.capture][0]
    return rows


def severe_holds(rows, pts):
    """Match adjacent shown IDs, including all intervening replaced pictures.

    Source PTS gaps apply to transmitted samples only. An admission drop can
    therefore also explain one. Never subtract times across the endpoints.
    """
    if len(pts) != len(rows):
        raise ValueError("incomplete source PTS join")
    counts = dict(total=0, sync=0, source50=0, source80=0, sync_and_source50=0,
                  unknown_source=0, reordered=0)
    previous = None
    for index, frame in enumerate(rows):
        if "presented_us" not in frame.times:
            continue
        if previous is not None:
            gap = frame.times["presented_us"] - rows[previous].times["presented_us"]
            if gap <= 0:
                counts["reordered"] += 1
            if gap >= 80_000:
                counts["total"] += 1
                sync = any(f.keyframe for f in rows[previous + 1:index + 1])
                counts["sync"] += sync
                pairs = list(zip(pts[previous:index], pts[previous + 1:index + 1]))
                if any(a is None or b is None or b <= a for a, b in pairs):
                    counts["unknown_source"] += 1
                else:
                    longest = max(b - a for a, b in pairs)
                    counts["source50"] += longest >= 50_000_000
                    counts["source80"] += longest >= 80_000_000
                    counts["sync_and_source50"] += sync and longest >= 50_000_000
        previous = index
    return {"hold80_" + name: value for name, value in counts.items()}


def arm(path, host_path, workload, bounds=None):
    phases, pulled, written = trial.read_host(host_path)
    if len(phases) != 1:
        raise ValueError("expected exactly one measured phase per trace")
    return measure_phase(path, workload, phases[0], pulled, written, bounds)


def measure_phase(path, workload, phase, pulled, written, bounds=None, config=None):
    if bounds and (phase.start, phase.end) != bounds:
        raise ValueError("annotated phase differs from manual bounds")
    start, end = phase.start + 2_000_000_000, phase.end - 2_000_000_000
    secs = (end - start) / 1e9
    if secs <= 0:
        raise ValueError("phase too short")
    rows = checked_rows(trial.read_phone(path / "phone.csv"), pulled, written, start, end)
    lines = (path / "host.log").read_text().splitlines()
    mode = next((re.search(r"width: (\d+), height: (\d+), refresh_millihertz: (\d+)", l)
                 for l in lines if "capturing desktop display" in l), None)
    if not mode:
        raise ValueError("missing negotiated display mode")
    if not any("capture and display lease released" in l for l in lines):
        raise ValueError("missing capture teardown")
    if config is None:
        config = next((fields(l) for l in lines if "gop_trial configured " in l), {})
    keys = [f for f in rows if f.keyframe]
    payload = sum(f.size for f in rows)
    selected = {f.capture for f in (rows[0], rows[-1])}
    boundaries = [stamp(l) for l in lines if "host wrote media frame" in l and
                  int(fields(l)["frame_id"]) in selected]
    if len(boundaries) != 2 or boundaries[0] >= boundaries[1]:
        raise ValueError("unable to bound host statistics")
    if bounds is None:
        work = (path / "workload.log").read_text().splitlines()
        first = next((stamp(l) for l in work if l.endswith("phase=" + workload)), None)
        last = next((stamp(l) for l in work if l.endswith("complete")), None)
        if first is None or last is None or not first <= boundaries[0] <= boundaries[1] <= last:
            raise ValueError("native workload does not enclose measured interval")
    actual_rate = ("capped" if int(config["window_ms"]) else "average") if config else phase.rate
    report = dict(arm=path.name, workload=workload, width=mode[1], height=mode[2],
                  target_hz=int(mode[3]) / 1000, rate=actual_rate, requested_gop_seconds=phase.gop,
                  target_bps=config.get("target_bps"), window_ms=config.get("window_ms"),
                  peak_percent=config.get("peak_percent"), seconds=secs, inputs=len(rows), syncs=len(keys))
    report["target_window_bytes"] = (int(config["target_bps"]) * int(config["window_ms"])
                                     * int(config["peak_percent"]) / 800000
                                     if actual_rate == "capped" and config else None)
    report["payload_bps"] = payload * 8 / secs
    report["sync_payload_pct"] = sum(f.size for f in keys) * 100 / payload
    for ms in (100, 1000):
        report[f"peak_read_{ms}ms_bps"] = peak_bps(rows, ms * 1000)
    describe(report, "sync_bytes", [f.size for f in keys])
    describe(report, "delta_bytes", [f.size for f in rows if not f.keyframe])
    describe(report, "actual_gop_ms", [(b.capture - a.capture) / 1e6 for a, b in zip(keys, keys[1:])])
    for stage in trial.STAGES:
        outcomes = sum(stage in f.times for f in rows)
        report[f"{stage}_count"] = outcomes
        report[f"{stage}_per_s"] = outcomes / secs
        groups, disorder = trial.gaps_by_keyframe(rows, stage)
        report[f"{stage}_reordered"] = disorder
        for name, gaps in (("all", [gap for v in groups.values() for gap, _ in v]),
                           ("sync", [gap for gap, _ in groups["sync"]])):
            prefix = f"{stage}_{name}_gap_ms"
            describe(report, prefix, gaps)
            report[f"{prefix}_ge80"] = sum(x >= 80 for x in gaps)
            report[f"{prefix}_ge50"] = sum(x >= 50 for x in gaps)
    for name, group in (("sync", keys), ("delta", [f for f in rows if not f.keyframe])):
        describe(report, name + "_encode_ms", [pulled[f.capture][1] / 1000 for f in group])
        describe(report, name + "_write_ms", [written[f.capture][1] / 1000 for f in group])
        for label, a, b in (("decode", "decode_start_us", "decoded_us"),
                            ("decode_end_to_drawable", "decoded_us", "presented_us"),
                            ("offer_to_drawable", "offered_us", "presented_us")):
            describe(report, f"{name}_{label}_ms",
                     [(f.times[b] - f.times[a]) / 1000 for f in group if a in f.times and b in f.times])
    pts = [pulled[f.capture][2] for f in rows]
    report.update(severe_holds(rows, pts))
    describe(report, "transmitted_source_pts_gap_ms",
             [(b-a)/1e6 for a,b in zip(pts, pts[1:]) if a is not None and b is not None and b>a])
    for kind, match in (("host", "host network transmitted_fps="),
                        ("capture", "host performance capture_fps=")):
        samples = [(stamp(l), fields(l)) for l in lines if match in l]
        complete = scoped_samples(samples, *boundaries)
        report[kind + "_full_report_windows"] = len(complete)
        if kind == "capture":
            report["capture_fps_median"] = statistics.median(float(f["capture_fps"]) for f in complete) if complete else None
        else:
            cpu = [int(f["cpu_one_core_millipercent"])/1000 for f in complete if "cpu_one_core_millipercent" in f]
            report["host_one_core_pct_median"] = statistics.median(cpu) if cpu else None
            report["host_rss_peak_bytes"] = max((int(f["resident_bytes"]) for at, f in samples
                                                if boundaries[0] <= at <= boundaries[1] and "resident_bytes" in f),
                                               default=None)
    rss = []
    lo, hi = (f.times["receiver_read_elapsed_us"] / 1e6 for f in (rows[0], rows[-1]))
    for l in lines:
        if "remote receiver statistics" in l:
            sample = re.search(r"elapsed_secs: (\d+).*?resident_bytes: Some\((\d+)\)", l)
            # The wire truncates elapsed seconds. Require the whole one-second bracket inside.
            if sample and lo <= int(sample[1]) and int(sample[1]) + 1 <= hi:
                rss.append(int(sample[2]))
    report["phone_rss_samples"] = len(rss)
    report["phone_rss_peak_bytes"] = max(rss, default=None)
    submitted = [f for f in rows if "submit_us" in f.times]
    report["recording_active_frames"] = sum(f.recording == 1 for f in submitted)
    report["recording_unknown_frames"] = sum(f.recording not in (0,1) for f in submitted)
    for name, first, last in (("offer_to_draw", "offered_us", "draw_start_us"),
                              ("acquire", "acquire_start_us", "acquired_us"),
                              ("submit_to_gpu", "submit_us", "gpu_start_us"),
                              ("gpu", "gpu_start_us", "gpu_end_us"),
                              ("gpu_to_drawable", "gpu_end_us", "presented_us"),
                              ("offer_to_drawable", "offered_us", "presented_us"),
                              ("decode_start_to_drawable", "decode_start_us", "presented_us")):
        values = [(f.times[last] - f.times[first]) / 1000 for f in rows
                  if first in f.times and last in f.times and f.times[last] >= f.times[first]]
        report[name + "_count"] = len(values)
        describe(report, name + "_ms", values)
    for event in ("skipped", "replaced_us", "render_failed_us"):
        report[event + "_count"] = sum(event in f.times for f in rows)
    report["missing_present_outcomes"] = sum(
        "presented_us" not in f.times and "skipped" not in f.times for f in submitted
    )
    return report


def compact_report(reports, exclusions):
    lines = [
        "# Physical receiver comparisons", "",
        "Each row excludes two seconds at both ends of the marked workload. Only matched, complete traces are included.",
        "Rates use complete AVCC payloads. The peak is the largest rolling 100 ms read total. Drawable times use the iPhone compositor clock.", "",
        "| Arm | Workload | Seconds | Capture FPS¹ | Read / drawable FPS | Payload / 100 ms peak (Mbps) | Median / max sync (kB) | Median sync gap (ms) | ≥80 ms at sync / all |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|"]
    def display(value, scale=1):
        return "—" if value is None else f"{value / scale:.1f}"
    for r in reports:
        lines.append(
            f"| {r['arm']} | {r['workload']} | {r['seconds']:.1f} | {display(r['capture_fps_median'])} | "
            f"{r['receiver_read_elapsed_us_per_s']:.1f} / {r['presented_us_per_s']:.1f} | "
            f"{display(r['payload_bps'],1e6)} / {display(r['peak_read_100ms_bps'],1e6)} | "
            f"{display(r['sync_bytes_p50'],1000)} / {display(r['sync_bytes_max'],1000)} | "
            f"{display(r['presented_us_sync_gap_ms_p50'])} | "
            f"{r['presented_us_sync_gap_ms_ge80']} / {r['presented_us_all_gap_ms_ge80']} |")
    lines += ["", "¹ Median host capture rate from complete reporting windows within the trimmed interval. "
              "Capture rate varies with workload and host load. Missing values indicate unavailable samples.",
              "", "The CSV includes all four percentiles, resource sample counts, host CPU and RSS, "
              "receiver RSS, delivery intervals, recording state and frame outcomes.", "",
              "## Exclusions", ""] + [f"- {e}" for e in exclusions]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run_dir", type=Path)
    parser.add_argument("--summary", type=Path, help="also write a compact Markdown table")
    args = parser.parse_args()
    writer = None
    reports, exclusions = [], []
    for path in sorted(args.run_dir.iterdir()):
        if not (path/"host.log").is_file():
            continue
        try:
            if (path/"bounds").exists():
                records = [l.split() for l in (path/"bounds").read_text().splitlines()]
                tasks = [(path/(name+"-host.log"), name, (int(a),int(b))) for _,name,a,b in records]
            else:
                work = (path/"workload.log").read_text()
                name = re.search(r"phase=(\w+)",work)
                if not name:
                    raise ValueError("missing native workload or manual bounds")
                tasks = [(path/"host.log",name[1],None)]
        except (OSError, ValueError) as err:
            exclusions.append(f"{path.name}: {err}")
            print("excluded " + exclusions[-1], file=sys.stderr)
            continue
        for host, name, bounds in tasks:
            try:
                row = arm(path,host,name,bounds)
            except (OSError, ValueError, KeyError) as err:
                exclusions.append(f"{path.name}/{name}: {err}")
                print("excluded " + exclusions[-1], file=sys.stderr)
                continue
            reports.append(row)
            if writer is None:
                writer = csv.DictWriter(sys.stdout, list(row))
                writer.writeheader()
            writer.writerow({k:(round(v,4) if isinstance(v,float) else v) for k,v in row.items()})
    if args.summary:
        args.summary.write_text(compact_report(reports, exclusions))
    if writer is None:
        parser.exit(1,"No complete matched trials.\n")


if __name__ == "__main__":
    main()
