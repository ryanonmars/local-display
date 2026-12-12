"""One authenticated, synthetic Network.framework trial. Run from repo root.

Build PhoneNetworkBench via run.sh with BENCH_INSTALL_ONLY=1 first. Use
--device with an unlocked development device. Run this file with --help.
No product bundle, pairing database, saved secrets or display session.
"""
import argparse
import fcntl
import os
from pathlib import Path
import re
import runpy
import subprocess as sp
import sys
import time
import uuid

HERE = Path(__file__).resolve().parent
BUNDLE = "com.ryanpoelker.localdisplay.networkbench"
MODES = ("lan", "lan-video", "auto", "direct", "direct-video", "rx-only", "tx-only", "dual")


def public_key(trace, child):
    # Keys only cross the local pipe and Xcode's already-paired console.
    for _ in range(200):
        match = re.search(r"^LD_PUBLIC ([a-zA-Z0-9+/]{43}=)$", trace.read_text(errors="replace"), re.M)
        if match:
            return match[1]
        if child.poll() is not None:
            break
        time.sleep(.1)
    raise RuntimeError("missing public key, check device unlock and development console")


def verify_arms(tx, rx, dual):
    for prefix in ("", "B_") if dual else ("",):
        for stream, tag in [(tx, "TX_AUTH"), (tx, "SENT"), (rx, "RX_AUTH"), (rx, "DONE")]:
            if not re.search("^" + prefix + "LD_" + tag + " ", stream, re.M):
                raise ValueError("incomplete trial, missing " + prefix + tag)


def observe(source, seconds, directory):
    # Strip all addresses, names and ports. Scope to the sender process.
    start = time.monotonic()
    with (directory / "counter").open("x") as file:
        for i in range(seconds + 25):
            if source.poll() is not None:
                break
            output = sp.run(["nettop", "-n", "-x", "-L", "1", "-p", str(source.pid),
                             "-J", "interface,bytes_in,bytes_out"], capture_output=True,
                            text=True, timeout=5).stdout
            for line in output.splitlines():
                row = line.split(",")
                if len(row) >= 4 and row[0].startswith("udp") and re.fullmatch("[a-zA-Z0-9]+", row[1]):
                    print(time.monotonic(), row[1], int(row[2]), int(row[3]), file=file)
            time.sleep(max(0, start + i + 1 - time.monotonic()))


def run(args, directory):
    def device(*cmd):
        return ["xcrun", "devicectl", "device", *cmd, "--device", args.device]

    lock = sp.check_output(device("info", "lockState"), text=True, timeout=15)
    if "passcodeRequired: false" not in lock:
        raise ValueError("development device locked")
    run_id = directory.name
    tx, rx = directory / "tx", directory / "rx"
    # Use a binary from this checkout, without touching a signed Mac app.
    source = directory / "source"
    sp.run(["xcrun", "swiftc", "-parse-as-library", "-swift-version", "6", "-O",
            HERE / "PeerProbe.swift", "-o", source], check=True)
    sys.path.insert(0, str(HERE.parent / "macos"))
    gateway = [] if args.no_gateway else [runpy.run_path(str(HERE.parent / "macos/display-route.py"))["gateway"]()[1]]
    host = mobile = None
    try:
        with tx.open("x") as t, rx.open("x") as r:
            host = sp.Popen([source, run_id, args.mode, str(args.seconds), "1" if args.small else "40"],
                            stdin=sp.PIPE, stdout=t, stderr=t, text=True)
            peer = public_key(tx, host)
            mobile = sp.Popen(device("process", "launch") + ["--terminate-existing", "--console",
                              "--timeout", "109", BUNDLE, "--", "--peer-probe", run_id,
                              args.mode, peer, *gateway], stdout=r, stderr=r)
            host.stdin.write(public_key(rx, mobile) + "\n")
            host.stdin.close()
            (directory / "clock").write_text(f"{args.mode} {time.monotonic()} {time.time()}\n")
            observe(host, args.seconds, directory)
            if host.wait(timeout=3):
                raise ValueError("sender failed, inspect local tx trace")
            mobile.wait(timeout=12)
            sender, receiver = (f.read_text(errors="replace") for f in (tx, rx))
            verify_arms(sender, receiver, args.mode == "dual")
            for line in (sender + "\n" + receiver).splitlines():
                if re.match(r"^(B_)?LD_(SENT|DONE|[TR]X_AUTH) ", line):
                    print(line)
            if not (directory / "counter").stat().st_size:
                raise ValueError("no per-socket route evidence, exclude this trial")
    finally:
        for child in host, mobile:
            if child is not None and child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except sp.TimeoutExpired:
                    child.kill()
                    child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=MODES)
    parser.add_argument("--device", required=True)
    parser.add_argument("--seconds", type=int, default=20)
    parser.add_argument("--small", action="store_true", help="88-byte heartbeats instead of 40 × 1152 bytes")
    parser.add_argument("--no-gateway", action="store_true", help="omit receiver-to-private-router echo timing")
    args = parser.parse_args()
    if not 2 <= args.seconds <= 60 or not re.fullmatch("[A-Za-z0-9-]+", args.device):
        parser.error("expected a development device identifier and 2–60 seconds")
    os.umask(0o077)
    base = HERE.parents[2] / "target/dev/perf"
    base.mkdir(parents=True, exist_ok=True)
    with (base / "receiver.lock").open("a") as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        folder = base / "direct-probes" / str(uuid.uuid4()).upper()
        folder.mkdir(parents=True)
        print(folder, flush=True)
        run(args, folder)


if __name__ == "__main__":
    main()
