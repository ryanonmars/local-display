"""Summarize one or more raw peer_probe.py output directories offline.

Times are milliseconds, nearest rank p50/p95/p99/max. All arrival gaps
use a single receiver clock. Echo RTT uses a single sender clock. This is
a synthetic transport fixture, without capture, video, decode or display.
"""
from collections import Counter
import math
from pathlib import Path
import re
import sys

from peer_probe import verify_arms


def stats(values):
    xs = sorted(values)
    return "/".join(f"{xs[math.ceil(len(xs)*p)-1]:.2f}" for p in (.5, .95, .99, 1)) if xs else "n/a"


def cadence(events):
    # Count only increasingly recent units, once each. No credit for
    # duplicate or late sequence numbers, even between the two paths.
    newest = 0
    stamps = []
    for t, seq in sorted(events):
        if seq > newest:
            stamps.append(t)
            newest = seq
    gaps = [(b-a)/1e6 for a, b in zip(stamps, stamps[1:])]
    return len(stamps), stats(gaps), sum(g >= 80 for g in gaps)


def arm(tx, rx, prefix):
    def rows(text, name):
        return [line.split()[1:] for line in text.splitlines() if line.startswith(prefix + "LD_" + name + " ")]

    sent, = rows(tx, "SENT")
    done, = rows(rx, "DONE")
    planned, width, skipped, failed, peak, start = map(int, sent[:6])
    packets = rows(rx, "READ")
    stamps = rows(tx, "TX")
    source = {int(i): (int(t), int(echo), int(recv)) for i, t, echo, recv in stamps}
    sink = {int(i): (int(t), int(end), int(count)) for i, t, end, count in packets}
    received = sum(count for _, _, count in sink.values())
    if (not sink or width not in (1, 40) or len(source) != len(stamps) or len(sink) != len(packets)
            or not sink.keys() <= source.keys() <= set(range(1, planned+1))
            or len(source) + skipped != planned or not 1 <= int(done[0]) - received <= 100):
        raise ValueError("inconsistent packet accounting")
    for i, (sent_at, echo, remote) in source.items():
        if bool(remote) != bool(echo) or (echo and (echo < sent_at or i not in sink)):
            raise ValueError("inconsistent echoed timestamp")
        if i in sink:
            t, end, count = sink[i]
            if not (t <= end and 1 <= count <= width and (not remote or t <= remote <= end)):
                raise ValueError("inconsistent arrival")
    complete = [(end, i) for i, (_, end, count) in sink.items() if count == width]
    rtts = [(echo-t)/1e6 for t, echo, _ in source.values() if echo]
    print(prefix + "units", len(complete), "/", planned, "sender skipped/errors/peak", skipped, failed, peak,
          "missing packets", width * len(source) - received, "echoes", len(rtts), "RTT", stats(rtts),
          "fresh/gaps/holds>=80", *cadence(complete))
    return start, planned, [(first, i) for i, (first, _, _) in sink.items()]


def report(folder):
    tx, rx = [(folder / n).read_text(errors="replace") for n in ("tx", "rx")]
    dual = bool(re.search(r"^B_LD_", tx + "\n" + rx, re.M))
    verify_arms(tx, rx, dual)
    counters = Counter()
    for line in (folder / "counter").read_text().splitlines():
        _, interface, _, total = line.split()
        counters[interface] = max(counters[interface], int(total))
    if not any(counters.values()):
        raise ValueError("missing sender counters")
    print(folder.name, "peak observed socket bytes sent", dict(counters))
    start, planned, primary = arm(tx, rx, "")
    if dual:
        other_start, other_count, secondary = arm(tx, rx, "B_")
        if (start, planned) != (other_start, other_count):
            raise ValueError("inconsistent dual schedule")
        # The second path never carries media. A heartbeat cannot replace
        # a missing frame or complete a fragmented one.
        print("earliest FIRST packet only, fresh/gaps/holds>=80", *cadence(primary + secondary))
    lo, hi = min(primary)[0], max(primary)[0]
    echoes = [(int(s), int(e)) for s, e in re.findall(r"^LD_GW (\d+) (\d+)", rx, re.M) if lo <= int(s) <= hi]
    delays = [(e-s)/1e6 for s, e in echoes if e]
    print("receiver gateway replies", len(delays), "/", len(echoes),
          "RTT", stats(delays), ">=50", sum(x >= 50 for x in delays))


if __name__ == "__main__":
    for path in sys.argv[1:]:
        report(Path(path))
