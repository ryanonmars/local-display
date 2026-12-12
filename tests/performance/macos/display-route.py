"""Measure Mac-to-local-router RTT around a temporary display, without streaming.

Run from the workspace root after cargo build --locked -p display-platform-macos.
Use --observe 600 for a router-only control with no build or display.
No settings are changed. This probe measures gateway RTT.
"""
import argparse
import ipaddress
import json
import re
import subprocess
import time
from pathlib import Path

from gop_trial import distribution


def gateway():
    route = subprocess.check_output(["/sbin/route", "-n", "get", "default"], text=True)
    fields = dict(re.findall(r"^\s*(\w+):\s+(\S+)", route, re.M))
    address = ipaddress.IPv4Address(fields["gateway"])
    if not re.fullmatch(r"en\d+", fields["interface"]) or not any(
            address in ipaddress.ip_network(net)
            for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")):
        raise ValueError("requires a directly connected private IPv4 gateway")
    return fields["interface"], str(address)


def observation(samples, sent):
    """Estimate delay onset at probe send time, independently of reply order."""
    if not samples:
        raise ValueError("no replies from local gateway")
    # Keep the first reply per sequence number. Multiple probes may return
    # together after a single radio interruption.
    replies = {}
    for received, seq, ms in samples:
        if not 0 <= seq < sent:
            raise ValueError("unexpected gateway probe sequence")
        replies.setdefault(seq, (received - ms / 1000, ms))
    last = None
    spacing = []
    runs = 0
    for seq in range(sent):
        if seq not in replies:
            last = None
            continue
        start, ms = replies[seq]
        if ms < 50 or (seq - 1 in replies and replies[seq - 1][1] >= 50):
            continue
        if last is not None:
            spacing.append(1000 * (start - last))
        last = start
        runs += 1
    rtt = [ms for _, ms in replies.values()]
    return dict(replies=len(rtt), missing=sent - len(rtt), rtt_ms=distribution(rtt),
                late_replies=sum(ms >= 50 for ms in rtt), late_runs=runs,
                onset_spacing_ms=distribution(spacing))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--observe", type=int, metavar="PROBES",
                        help="router only, 50 ms probe interval, no quiet baseline required")
    count = parser.parse_args().observe
    if count is not None and not 2 <= count <= 7200:
        parser.error("supply 2 to 7200 probes")
    probe = Path("target/debug/macos-probe")
    if count is None and not probe.is_file():
        raise ValueError("build macos-probe first")
    route = gateway()
    samples = []
    display = None
    start = None
    begin = last_spike = time.monotonic()
    command = ["/sbin/ping", "-n", "-c", str(count or 3200), "-i", "0.05"]
    if count is not None:
        command.extend(["-s", "20"])
    ping = subprocess.Popen([*command, route[1]], stdout=subprocess.PIPE, text=True)
    try:
        for line in ping.stdout:
            now = time.monotonic()
            match = re.search(r"icmp_seq=(\d+).*time=([\d.]+)", line)
            if not match:
                if count is None and not display and now - begin > 80:
                    break
                continue
            seq, ms = int(match[1]), float(match[2])
            if ms >= 50 or (samples and seq != samples[-1][1] + 1):
                last_spike = now
            samples.append((now, seq, ms))
            if count is not None:
                continue
            if start is None:
                if now - begin > 80:
                    break
                if now - last_spike > 12 and len(samples) >= 180:
                    start = time.monotonic()
                    display = subprocess.Popen([str(probe), "virtual-display", "--hold-seconds", "25"])
            elif now - start > 82:
                break
        if count is not None:
            ping.wait(timeout=5)
    finally:
        ping.terminate()
        ping.wait()
        if display and display.wait() != 0:
            raise RuntimeError("display control failed, check display topology")
    if count is not None:
        if ping.returncode or gateway() != route:
            raise ValueError("incomplete gateway probe or route change")
        print(json.dumps(dict(interface=route[0], **observation(samples, count))))
        return
    if not start or samples[-1][0] < start + 82 or gateway() != route:
        raise ValueError("no clean baseline, incomplete samples or route change")
    print("Relative seconds | replies | >=50 ms | RTT ms p50/p95/p99/max")
    for lo, hi in ((-12, 0), (0, 25), (25, 50), (50, 75), (75, 82)):
        values = [ms for at, _, ms in samples if lo <= at - start < hi]
        print(f"{lo}..{hi} | {len(values)} | {sum(ms >= 50 for ms in values)} | {distribution(values)}")
    print("Sequence discontinuities:", sum(b[1] != a[1] + 1 for a, b in zip(samples, samples[1:])))


if __name__ == "__main__":
    main()
