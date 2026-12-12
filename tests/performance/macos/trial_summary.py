"""Join receiver_trial traces. Compare RUN directories in supplied order.

Times are p50/p95/p99/max ms. Only guarded source tags establish unique
pictures. Burst probes include replaced frames, using the drawable interval
spanning the probe, and exclude nearby syncs by input sequence only.
"""
from argparse import ArgumentParser
from collections import defaultdict
import json
from pathlib import Path
import re

from capture_matrix import live_summary, parse_producer, parse_tags
from gop_trial import distribution, drawable_recovery, read_events, read_host, read_phone, windows
from persistent_trial import validate_order
from keyframe_stages import timings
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


def block_report(rows, pulled, written, interventions):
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
        metrics = ("capture", "encode", "kB", "write_call", "enqueue", "read",
                   "read_gap_growth", "decode", "acquire", "gpu", "submit_to_shown", "drawable")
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
    return report


def resources(run):
    """Whole-session process measurements, separate from trimmed motion intervals."""
    samples = defaultdict(list)
    with (run / "host.log").open() as f:
        for line in f:
            if "host network " in line:
                for field, name, divisor in (
                    ("cpu_one_core_millipercent", "host_one_core_pct", 1000),
                    ("resident_bytes", "host_mib", 2**20),
                    ("rtt_ms", "rtt_ms", 1),
                    ("remote_keyframe_requests_total", "keyframe_requests_total", 1),
                ):
                    match = re.search(fr"\b{field}=(\d+(?:\.\d+)?)", line)
                    if match:
                        samples[name].append(float(match[1]) / divisor)
            elif "remote receiver statistics" in line:
                match = re.search(r"resident_bytes: Some\((\d+)\)", line)
                if match:
                    samples["receiver_mib"].append(int(match[1]) / 2**20)
    env = run / "environment"
    if env.exists():
        samples["system_gpu_pct"] = [int(v) for v in re.findall(r"gpu_percent=(\d+)", env.read_text())]
    return {k: dict(n=len(v), first=round(v[0], 2), last=round(v[-1], 2),
                    distribution=distribution(v)) for k, v in samples.items() if v}


def summarize(run, trim=2):
    blocks = windows(run.with_suffix(".log").read_text(), trim)
    frames = read_phone(run / "phone.csv")
    if any(f.recording == 1 for f in frames):
        raise ValueError("screen-recorded trial")
    with (run / "host.log").open() as log:
        _, _, pulled, written = read_events(log)
        log.seek(0)
        interventions = probes(log, frames)
        log.seek(0)
        tags = parse_tags(log) if any(name == "tags" for name, *_ in blocks) else {}
    groups = [(i, item, None) for i, item in enumerate(blocks)]
    if (run / "start").exists():
        phases, _, _ = read_host(run / "host.log")
        with (run / "host.log").open() as log:
            settings = [fields(line) for line in log if "gop_trial configured " in line]
            log.seek(0)
            modes = [fields(line).get("realtime") for line in log
                     if "vt_schedule realtime=" in line and "verified=1" in line]
        validate_order(phases, settings, pulled)
        if modes != ["1"] + ["0" if p.rate == "offline" else "1" for p in phases]:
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
        rows = checked_rows(frames, pulled, written, start, end)
        report = block_report(rows, pulled, written, interventions)
        if policy:
            report["policy"] = policy
        report.update(work=name, seconds=round(seconds, 3), drawable_fps=round(report["presented"]/seconds, 2),
                      mbps=round(sum(f.size for f in rows)*8 / seconds / 1e6, 2))
        if name == "tags" and tags:
            with (run / f"{i}-tags.log").open() as file:
                events = parse_producer(line for line in file if not line.startswith("source_mode="))
            report["tagged"] = live_summary(events, tags, frames, pulled, written, start, end)
        results.append(report)
    return results


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--trim", type=float, default=2)
    args = parser.parse_args()
    for path in args.runs:
        print(json.dumps({"run": path.name, "resources": resources(path), "blocks": summarize(path, args.trim)}, allow_nan=False))
