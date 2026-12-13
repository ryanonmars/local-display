"""Exercise a real Mac extension and the canvas model while streaming over loopback.

One host panel only. No screen content is saved. Two fresh signed processes
must release the lease, with a scratch placement restored in the second.
Does not synthesize mouse events, modify trust or open System Settings.
"""
from argparse import ArgumentParser
import fcntl
import os
from pathlib import Path
import re
import subprocess as sp
import time

from receiver_trial import MODES, host_pid, online, read, stop, verify_seam, wait_for


def cycle(args, name, prior):
    log = args.output / f"{name}.log"
    log.touch(exist_ok=False)
    before = online(require_idle=True)
    if len(before) != 1:
        raise RuntimeError("single built-in host required")
    scratch = args.output / "layout-probe"
    sp.run(["open", "-n", "-g", "-a", args.app, "--stderr", log,
            "--env", f"LOCAL_DISPLAY_TRIAL_LAYOUT={scratch}",
            "--args", "--verify-receiver-lifecycle", "1", "extend",
            str(MODES[args.height]), str(args.height), "60"], check=True)
    def observed(marker):
        text = read(log)
        if "lifecycle check failed" in text:
            raise RuntimeError("placement check failed, inspect the private log")
        return re.search(marker, text)
    streaming = wait_for(lambda: observed(r"lifecycle Quartz arrangement cycle=1 display_id=(\d+)"),
                         20, "no extended display")
    display = streaming[1]
    if online() != before | {int(display)} or int(display) in before:
        raise RuntimeError("not a new lease")
    started = time.monotonic()
    events = []
    crossings = []
    with (args.output / f"{name}-source.log").open("x") as source:
        producer = sp.Popen([args.tools / "desktop-workload", display, "38",
                             "target/dev/perf/motion.mp4", "scroll"], stdout=source, stderr=source)
        try:
            while time.monotonic()-started < 35:
                if observed("lifecycle disconnected cycle=1"):
                    break
                matches = re.findall(r"placement trial (moved|complete|restored) x=(-?\d+) y=(-?\d+)", read(log))
                if len(matches) > len(events):
                    event, x, y = matches[len(events)]
                    snapshot = sp.check_output(["target/debug/macos-probe", "inspect-display", display], text=True)
                    width, height = MODES[args.height], args.height
                    scale = 2 if height == 2048 else 1
                    if (f"({x}, {y}), {width}x{height} at 60 Hz, mirror=no" not in snapshot
                            or f"Desktop bounds {width//scale}x{height//scale} pt" not in snapshot):
                        raise RuntimeError("independent observer disagrees with the host")
                    # Test both sides of the actual cursor seam without moving the pointer.
                    crossings.append(verify_seam(int(display), (int(x), int(y)), height))
                    events.append((event, x, y))
                if producer.poll() is not None:
                    raise RuntimeError("workload stopped early")
                time.sleep(.1)
        finally:
            stop(producer)
    wait_for(lambda: observed("lifecycle cycles complete cycles=1"), 6, "missing lifecycle completion")
    # The completion log precedes AppKit shutdown. Keep the trial lock until
    # the next launch can safely reuse this same signed bundle.
    executable = args.app / "Contents/MacOS/display-desktop"
    wait_for(lambda: host_pid(executable) is None, 12, "arrangement host still running")
    if online() != before or not observed("capture and display lease released"):
        raise RuntimeError("missing release or incorrect final topology")
    if not observed("verified new scene after placement"):
        raise RuntimeError("no new rendered scene after placement")
    if not prior:
        if [row[0] for row in events] != ["moved"]*4 + ["complete"]:
            raise RuntimeError("missing placement observations")
    elif events != [("restored", *prior)] or not observed("placement trial restored .*changed=true"):
        raise RuntimeError("second host did not restore the saved origin")
    if crossings != (["right"] if prior else ["left", "above", "right", "below", "right"]):
        raise RuntimeError(f"unexpected display crossing order: {crossings}")
    print(name, events, crossings, "scene advanced, lease released", flush=True)
    return events[-1][1:]


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--app", type=Path, default=Path("target/dev/Local Display Dev.app"))
    parser.add_argument("--tools", type=Path, required=True)
    parser.add_argument("--height", type=int, choices=MODES, default=1440)
    args = parser.parse_args()
    os.umask(0o077)
    root = Path("target/dev/perf").resolve()
    args.output = args.output.resolve()
    args.app = args.app.resolve()
    if not args.output.is_relative_to(root) or not (args.tools / "desktop-workload").is_file():
        parser.error("new output under target/dev/perf and existing workload tools required")
    sp.run(["codesign", "--verify", "--strict", args.app], check=True)
    with (root / "receiver.lock").open("a") as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        args.output.mkdir()
        (args.output / "layout-probe").mkdir()
        first = cycle(args, "move", None)
        cycle(args, "reconnect", first)


if __name__ == "__main__":
    main()
