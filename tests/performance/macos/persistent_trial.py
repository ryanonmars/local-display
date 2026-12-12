"""Validate one uninterrupted four-encoder trial and write per-block CSV to stdout."""
import argparse
from bisect import bisect_left
import csv
from pathlib import Path
import re
import sys

import gop_trial
import rate_matrix


def fixture_cadence(updates, gaps, first, last):
    """Host clock only. A mutation is not evidence that the compositor ran."""
    if (not updates or updates[0] > first or updates[-1] < last or
            any(a >= b for a, b in zip(updates, updates[1:]))):
        raise ValueError("incomplete or unordered workload clock")
    ticks = [t for t in updates if first <= t < last]
    result = {"fixture_ticks": len(ticks)}
    rate_matrix.describe(result, "fixture_gap_ms", [(b-a)/1e6 for a, b in zip(ticks, ticks[1:])])
    # Do not infer missed draws from timer callbacks. Count how often the
    # workload was still running regularly during long source PTS gaps.
    # Membership follows the capture callback (phase boundary clock).
    # Compare only source PTS bounds against the workload clock.
    counts = [bisect_left(updates, end) - bisect_left(updates, end - length)
              for captured, end, length in gaps if first <= captured < last and length >= 50_000_000]
    result["source_gaps_with_two_ticks"] = sum(n >= 2 for n in counts)
    return result


def validate_order(phases, config, pulled):
    if len(phases) != 4 or len(config) != 5:
        raise ValueError("need a warm-up encoder and four fresh measured sessions")
    rates = [phase.rate for phase in phases]
    baseline = "offline" if "sparse" in rates else "average"
    candidate = "sparse" if "sparse" in rates else next(
        (r for r in rates if r in ("capped", "lowlat", "offline")), None)
    if not candidate or rates not in ([baseline, candidate, candidate, baseline],
                                      [candidate, baseline, baseline, candidate]):
        raise ValueError("expected ABBA or BAAB")
    if max(p.end - p.start for p in phases) - min(p.end - p.start for p in phases) > 250_000_000:
        raise ValueError("block lengths differ by over 250 ms")
    for i, phase in enumerate(phases):
        expected_gop = 60 if phase.rate == "sparse" else 1
        if phase.name != str(i) or phase.gop != expected_gop or (int(config[i+1]["window_ms"]) > 0) != (phase.rate == "capped"):
            raise ValueError("encoder configuration differs from phase marker")
        if not pulled.get(phase.start) or not pulled[phase.start][0]:
            raise ValueError("missing sync frame after encoder restart")
    if config[1] != config[4] or config[2] != config[3]:
        raise ValueError("repeated encoder settings differ")
    if candidate == "sparse" and any(c != config[0] for c in config[1:]):
        raise ValueError("sync experiment changed rate settings")


def validate_outcomes(report):
    presented = report["presented_us_count"]
    submitted = report["submit_us_count"]
    if not presented or presented + report["skipped_count"] != submitted:
        raise ValueError("incomplete drawable history")
    for stage, count in (("offer_to_drawable", presented), ("acquire", submitted),
                         ("gpu", submitted), ("offer_to_draw", submitted)):
        if report[stage + "_count"] != count:
            raise ValueError(f"incomplete {stage} instrumentation")
    if (report["decoded_us_count"] != report["inputs"] or
            submitted + report["replaced_us_count"] != report["decoded_us_count"] or
            report["render_failed_us_count"]):
        raise ValueError("unaccounted decoder or renderer outcome")
    if report["recording_active_frames"] or report["recording_unknown_frames"]:
        raise ValueError("recording enabled or status unknown")
    if report["missing_present_outcomes"] or report["presented_us_reordered"]:
        raise ValueError("missing or reordered drawable outcomes")


def analyze(path):
    log = path / "host.log"
    phases, pulled, written = gop_trial.read_host(log)
    lines = log.read_text().splitlines()
    config = [rate_matrix.fields(line) for line in lines if "gop_trial configured " in line]
    validate_order(phases, config, pulled)
    displays = [rate_matrix.fields(line) for line in lines if "capturing desktop display" in line]
    released = [rate_matrix.fields(line) for line in lines if "capture and display lease released" in line]
    if len(displays) != 1 or len(released) != 1 or displays[0]["display_id"] != released[0]["display_id"]:
        raise ValueError("expected one display lease and matching release")
    if displays[0].get("separate_cursor") != "true":
        raise ValueError("independent cursor was not negotiated")
    markers = [rate_matrix.fields(line) for line in lines if "gop_trial phase=" in line]
    workload = (path / "workload.log").read_text().splitlines()
    starts = [line for line in workload if " phase=" in line]
    if len(starts) != 1 or not re.search(r"phase=(\w+)", starts[0]):
        raise ValueError("expected a single continuous native workload")
    start = starts[0]
    # A runner stopping the fixture after the last marker may have no
    # 'complete' line. In that case require sampled process lifetime evidence.
    stops = [rate_matrix.stamp(line) for line in workload if line.endswith("complete")]
    if not stops:
        sample = None
        for line in (path / "system.log").read_text().splitlines():
            if re.fullmatch(r"\d+\.\d+", line):
                sample = float(line)
            elif sample is not None and line.endswith("/desktop-workload"):
                stops.append(sample)
    writes = [rate_matrix.stamp(line) for line in lines if "host wrote media frame" in line
              and phases[0].start <= int(rate_matrix.fields(line)["frame_id"]) < phases[-1].end - 2_000_000_000]
    if not stops or not writes or not rate_matrix.stamp(start) <= writes[0] < writes[-1] <= max(stops):
        raise ValueError("workload does not enclose measurement")
    name = re.search(r"phase=(\w+)", start)[1]
    clock = [line.split("=", 1)[1] for line in workload if line.startswith("updates_ns=")]
    credits = [rate_matrix.fields(line) for line in lines if "keyframe write credit " in line]
    gaps = [rate_matrix.fields(line) for line in lines if "capture_gap frame_id=" in line]
    results = []
    for i, phase in enumerate(phases):
        first, last = phase.start + 2_000_000_000, phase.end - 2_000_000_000
        report = rate_matrix.measure_phase(path, name, phase, pulled, written,
                                           bounds=(phase.start, phase.end), config=config[i+1])
        report["rate"] = phase.rate
        validate_outcomes(report)
        report["block"] = i
        report["restart_ms"] = int(markers[i]["restart_us"]) / 1000
        if report["restart_ms"] <= 0 or not report["syncs"]:
            raise ValueError("missing restart or periodic keyframes")
        keys = [d for d in credits if first <= int(d["frame_id"]) < last]
        if len(keys) != report["syncs"]:
            raise ValueError("keyframe counter trace incomplete")
        for field in ("stream_blocked", "connection_blocked", "stream_grants"):
            report[field + "_keys"] = sum(int(d[field]) > 0 for d in keys)
        report["capture_gaps_ge50"] = sum(first <= int(d["frame_id"]) < last
                                           and int(d["source_gap_ns"]) >= 50_000_000 for d in gaps)
        if clock:
            if len(clock) != 1 or any("source_pts_ns" not in gap for gap in gaps):
                raise ValueError("workload clock needs matching source timestamps")
            report.update(fixture_cadence(
                [int(t) for t in clock[0].split(",")],
                [(int(d["frame_id"]), int(d["source_pts_ns"]), int(d["source_gap_ns"])) for d in gaps],
                first, last))
        results.append(report)
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    rows = analyze(parser.parse_args().directory)
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0])
    writer.writeheader()
    writer.writerows(rows)
