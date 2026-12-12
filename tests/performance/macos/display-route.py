"""Measure Mac-to-local-router RTT around a temporary display, without streaming.

Run from the workspace root after cargo build --locked -p display-platform-macos.
No settings are changed. This is a route control, not a video latency test.
"""
import ipaddress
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


def main():
    probe = Path("target/debug/macos-probe")
    if not probe.is_file():
        raise ValueError("build macos-probe first")
    route = gateway()
    samples = []
    display = None
    start = None
    begin = last_spike = time.monotonic()
    ping = subprocess.Popen(["/sbin/ping", "-n", "-c", "3200", "-i", "0.05", route[1]],
                            stdout=subprocess.PIPE, text=True)
    try:
        for line in ping.stdout:
            now = time.monotonic()
            match = re.search(r"icmp_seq=(\d+).*time=([\d.]+)", line)
            if not match:
                if not display and now - begin > 80:
                    break
                continue
            seq, ms = int(match[1]), float(match[2])
            if ms >= 50 or (samples and seq != samples[-1][2] + 1):
                last_spike = now
            samples.append((now, ms, seq))
            if start is None:
                if now - begin > 80:
                    break
                if now - last_spike > 12 and len(samples) >= 180:
                    start = time.monotonic()
                    display = subprocess.Popen([str(probe), "virtual-display", "--hold-seconds", "25"])
            elif now - start > 82:
                break
    finally:
        ping.terminate()
        ping.wait()
        if display and display.wait() != 0:
            raise RuntimeError("display control failed, check display topology")
    if not start or samples[-1][0] < start + 82 or gateway() != route:
        raise ValueError("no clean baseline, incomplete samples or route change")
    print("Relative seconds | replies | >=50 ms | RTT ms p50/p95/p99/max")
    for lo, hi in ((-12, 0), (0, 25), (25, 50), (50, 75), (75, 82)):
        values = [ms for at, ms, _ in samples if lo <= at - start < hi]
        print(f"{lo}..{hi} | {len(values)} | {sum(ms >= 50 for ms in values)} | {distribution(values)}")
    print("Sequence discontinuities:", sum(b[2] != a[2] + 1 for a, b in zip(samples, samples[1:])))


if __name__ == "__main__":
    main()
