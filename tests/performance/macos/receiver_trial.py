"""Run a local extended-display trial with an already trusted Apple receiver.

Output belongs under ignored target/dev/perf. No mirror mode, test pairing,
phone unlock, trust mutation or user input injection. The mobile development
build must already be installed with automatic acceptance enabled.
"""
import argparse
import ctypes
import fcntl
import os
from pathlib import Path
import re
import signal
import subprocess as sp
import time

from gop_trial import read_events, read_phone, windows

MOBILE = "com.ryanpoelker.localdisplay.mobile"
MODES = {720: 1280, 1080: 1920, 1440: 2560, 1536: 2048, 2048: 2732}
MIX = [("static", 20), ("scroll", 65), ("movement", 45), ("video", 145), ("tags", 85)]
STYLES = [s for s, _ in MIX] + ["resize"]
NEGOTIATION = re.compile(
    r"capturing desktop display display_id=(\d+) kind=Extend.*?width: (\d+), "
    r"height: (\d+), refresh_millihertz: 60000.*?separate_cursor=true")


def online():
    cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    ids, count = (ctypes.c_uint32 * 64)(), ctypes.c_uint32()
    if cg.CGGetOnlineDisplayList(len(ids), ids, ctypes.byref(count)) or count.value == len(ids):
        raise RuntimeError("unable to enumerate display topology")
    return set(ids[:count.value])


def read(path):
    return path.read_text(errors="replace") if path.exists() else ""


def wait_for(check, seconds, reason):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        value = check()
        if value:
            return value
        time.sleep(.2)
    raise RuntimeError(reason)


def host_pid(exe):
    rows = sp.check_output(["ps", "-A", "-o", "pid=,comm="], text=True)
    for line in rows.splitlines():
        pid, _, path = line.strip().partition(" ")
        if path.strip() == str(exe):
            return int(pid)
    return None


def verify_display(info, before, current, height):
    display, w, h = map(int, info.groups())
    if ((w, h) != (MODES[height], height) or display in before
            or current != before | {display}):
        raise RuntimeError("unexpected topology or negotiated mode")
    return str(display)


def schedule(args):
    if args.order:
        return [(args.work, 4 * args.seconds + 7)]
    if args.work == "endurance":
        return MIX * 5
    if args.work == "quick":
        return [(s, args.seconds) for s in STYLES]
    return [(args.work, args.seconds)]


def receiver_launch(credit, fresh):
    # Negotiate once, before the peer creates Quinn. Keep the normal
    # 1 MiB connection budget and the existing pinned media protocol.
    if credit not in (512, 1024):
        raise ValueError("unsupported stream credit")
    settings = '{"LOCAL_DISPLAY_TRIAL_FULL_CREDIT":"' + str(int(credit == 1024)) + '"}'
    flags = ["--terminate-existing", "--console", "--environment-variables",
             settings, MOBILE, "--trace-frame-pacing"]
    if fresh:
        flags.append("--fresh-drawables")
    return flags


def ready(log, credit):
    marker = re.search(r"FRAME_PACING_TRACE ready schema=2 capacity=(\d+) credit_kib=(\d+)", log)
    if marker and tuple(map(int, marker.groups())) != (126000, credit):
        raise RuntimeError("incorrect trace capacity or receiver stream credit")
    return bool(marker)


def stop(child):
    if child and child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=5)
        except sp.TimeoutExpired:
            child.kill()
            child.wait()


def sample_environment(file):
    # Never save the registry dump. These counters are system-wide and may
    # be absent. pmset reports recorded warnings, not die temperatures.
    try:
        raw = sp.check_output(["ioreg", "-r", "-d1", "-c", "AGXAccelerator"],
                              timeout=2, text=True, errors="replace")
        gpu = re.findall(r'"Device Utilization %"=(\d+)', raw)
        power = sp.check_output(["pmset", "-g", "therm"], timeout=2, text=True)
    except (OSError, sp.SubprocessError):
        print(time.monotonic(), "unavailable", file=file, flush=True)
        return
    no_warning = "No thermal warning level has been recorded" in power
    print(time.monotonic(), f"gpu_percent={gpu[0] if len(gpu) == 1 else 'unknown'}",
          f"no_thermal_warning={'yes' if no_warning else 'unknown'}", file=file, flush=True)


def exercise(args, output, display, pid, schedule_file):
    executable = args.tools / "Trial.app/Contents/MacOS/display-desktop"
    server = sp.check_output(["pgrep", "-x", "WindowServer"], text=True).split()[0]
    deadline = time.monotonic()
    next_sample = deadline
    with (output / "monitor").open("x") as monitor, (output / "environment").open("x") as environment:
        for i, (style, length) in enumerate(schedule(args)):
            start, deadline = deadline, deadline + length
            print("block", i, style, start, deadline, time.monotonic(), file=schedule_file, flush=True)
            print(output.name, style, length, flush=True)
            cmd = ([args.tools / "tagged-motion", display, str(length + 3)] if style == "tags"
                   else [args.tools / "desktop-workload", display, str(length + 3), args.movie, style])
            with (output / f"{i}-{style}.log").open("x") as source:
                env = None
                if args.document_clock:
                    env = dict(os.environ, LOCAL_DISPLAY_DOCUMENT_TAG="1",
                               LOCAL_DISPLAY_WORKLOAD_CLOCK=args.document_clock)
                    print(f"document_clock={args.document_clock}", file=source, flush=True)
                elif args.geometry_clock:
                    env = dict(os.environ, LOCAL_DISPLAY_TRACE_UPDATES="1",
                               LOCAL_DISPLAY_ELLIPSE=str(int(args.ellipse)),
                               LOCAL_DISPLAY_WORKLOAD_CLOCK=args.geometry_clock)
                    print(f"geometry_clock={args.geometry_clock}", file=source, flush=True)
                    print("trajectory=" + ("ellipse" if args.ellipse else "original"), file=source, flush=True)
                child = sp.Popen(cmd, stdout=source, stderr=sp.STDOUT, env=env)
                try:
                    while time.monotonic() < deadline:
                        if child.poll() is not None or host_pid(executable) != pid:
                            raise RuntimeError("workload or host stopped unexpectedly")
                        sample = sp.check_output(["ps", "-p", f"{pid},{server},{child.pid}",
                                                  "-o", "pid=,pcpu=,rss="], text=True)
                        print(i, style, time.monotonic(), time.time(),
                              ";".join(sample.strip().splitlines()), file=monitor, flush=True)
                        if args.work == "endurance" and time.monotonic() >= next_sample:
                            sample_environment(environment)
                            next_sample += 30
                        if args.order and not (output / "start").exists():
                            wait = start + 3 - time.monotonic()
                            if wait > 0:
                                time.sleep(wait)
                            (output / "start").touch(exist_ok=False)
                        time.sleep(max(0, min(5, deadline - time.monotonic())))
                finally:
                    stop(child)
        print("finished", time.monotonic(), file=schedule_file, flush=True)


def check_trace_writer(log, writer, probe):
    if (log.count(f"trial_trace writer={writer}\n") != 1
            or log.count("trial_trace complete lost=0\n") != 1
            or log.count("trial_trace injected_pull=240\n") != int(probe)):
        raise ValueError("incomplete trace, unexpected writer or unverified logging delay")


def validate(output, schedule_file):
    blocks = windows(read(schedule_file), 2)
    with (output / "host.log").open(errors="replace") as f:
        _, _, pulled, written = read_events(f)
    frames = read_phone(output / "phone.csv")
    if (not frames or any(f.capture not in written or f.capture not in pulled for f in frames)
            or any(f.recording == 1 for f in frames)):
        raise ValueError("missing, stale, unmatched or screen-recorded trace")
    for task, left, right in blocks:
        if task != "static" and not any(
                left <= f.capture < right and "presented_us" in f.times for f in frames):
            raise ValueError(f"no drawable samples in {task}")
    return len(frames)


def confirm_repair(frames, host_log, ordinal=240):
    # A repair can replay the same raw frame. Use decoder input order, not
    # a dict keyed by capture timestamps. Withheld deltas never enter the sink.
    events = re.findall(r"host decoder receipt frame_id=(\d+) sync=(true|false) outcome=(\w+)", host_log)
    if [e[2] for e in events].count("RequestSync") != 1:
        raise ValueError("expected one repair request")
    fault = next(i for i, e in enumerate(events) if e[2] == "RequestSync")
    if (fault != ordinal - 1 or len(frames) <= ordinal + 4 or len(events) <= ordinal
            or events[fault][0] != str(frames[fault].capture)
            or "decoded_us" in frames[fault].times):
        raise ValueError("inconsistent simulated loss")
    following = next((e for e in events[ordinal:] if e[2] != "WaitingForSync"), None)
    repair = frames[ordinal]
    if (following != (str(repair.capture), "true", "Decoded") or not repair.keyframe
            or any("decoded_us" not in f.times for f in frames[ordinal:ordinal+5])):
        raise ValueError("decoder did not resume from a confirmed sync frame")
    before = next((f for f in reversed(frames[:fault]) if "presented_us" in f.times), None)
    after = next((f for f in frames[ordinal:] if "presented_us" in f.times), None)
    if not before or not after or after.times["presented_us"] <= before.times["presented_us"]:
        raise ValueError("missing presentation around repair")
    return dict(repair_bytes=repair.size, repair_presented=after == repair,
                gap_ms=(after.times["presented_us"] - before.times["presented_us"])/1000)


def run(args, directory, cycle, height, label, console):
    stem = f"run-{cycle}-{height}"
    output = directory / stem
    output.mkdir()
    log = output / "host.log"
    schedule_file = directory / (stem + ".log")
    bundle = args.tools / "Trial.app"
    exe = bundle / "Contents/MacOS/display-desktop"
    if host_pid(exe):
        raise RuntimeError("trial app already running")
    before = online()
    saves = read(console).count("FRAME_PACING_TRACE saved")
    env = dict(RUST_LOG="info,display_desktop::session::host=trace,display_desktop::session::burst_trial=trace",
               LOCAL_DISPLAY_GOP_TRIAL_START=str(output / "untriggered"),
               LOCAL_DISPLAY_GOP_SESSION_SECONDS=str(args.gop),
               LOCAL_DISPLAY_INDEPENDENT_CURSOR="1")
    if args.defaults:
        del env["LOCAL_DISPLAY_GOP_TRIAL_START"]
        del env["LOCAL_DISPLAY_GOP_SESSION_SECONDS"]
    if args.interval:
        env["LOCAL_DISPLAY_CAPTURE_INTERVAL"] = args.interval
    if args.demand:
        env["LOCAL_DISPLAY_TRIAL_DEMAND"] = "1"
    if args.receipts:
        env["LOCAL_DISPLAY_TRIAL_RECEIPTS"] = "1"
    if args.sparse:
        env["LOCAL_DISPLAY_GOP_SESSION_RATE"] = "sparse"
    elif args.offline:
        env["LOCAL_DISPLAY_GOP_SESSION_RATE"] = "offline"
    if args.order:
        env.update(LOCAL_DISPLAY_GOP_TRIAL_START=str(output / "start"),
                   LOCAL_DISPLAY_GOP_SESSION_RATE="sparse" if args.sparse else "offline",
                   LOCAL_DISPLAY_TRIAL_ORDER=args.order,
                   LOCAL_DISPLAY_TRIAL_SECONDS=str(args.seconds))
    if args.filler:
        env["LOCAL_DISPLAY_FILLER_ORDER"] = args.filler
    if args.tags:
        env["LOCAL_DISPLAY_CAPTURE_TAGS"] = "1"
    if args.trace_writer:
        env["LOCAL_DISPLAY_TRIAL_TRACE"] = args.trace_writer
        env["LOCAL_DISPLAY_TRIAL_DELAY_LOG"] = str(int(args.probe_slow_trace))
    cmd = ["open", "-n", "-g", "-a", str(bundle), "--stderr", str(log)]
    for key, value in env.items():
        cmd += ["--env", f"{key}={value}"]
    pid = None
    log.touch(mode=0o600, exist_ok=False)
    try:
        if sp.call(cmd + ["--args", "--trial-offer", args.route, label, "extend",
                          str(MODES[height]), str(height), "60"]):
            raise RuntimeError("LaunchServices rejected trial")
        pid = wait_for(lambda: host_pid(exe), 8, "host launch failed")
        def negotiated():
            if host_pid(exe) != pid:
                raise RuntimeError("trial exited before negotiation, check private host.log")
            return NEGOTIATION.search(read(log))
        info = wait_for(negotiated, 42, "no negotiated extended display")
        display = verify_display(info, before, online(), height)
        with (output / "topology.log").open("x") as topo:
            sp.run(["target/debug/macos-probe", "inspect-display", display],
                   stdout=topo, stderr=topo, check=True)
        if f"{MODES[height]}x{height} at 60 Hz, mirror=no" not in read(output / "topology.log"):
            raise RuntimeError("unexpected active display mode")
        wait_for(lambda: read(console).count("FRAME_PACING_TRACE start") > saves,
                 6, "receiver did not start tracing")
        with schedule_file.open("x") as f:
            exercise(args, output, display, pid, f)
    finally:
        active = host_pid(exe)
        if active and (pid is None or pid == active):
            os.kill(active, signal.SIGTERM)
        wait_for(lambda: not host_pid(exe), 12, "trial host still running")
        wait_for(lambda: online() == before, 8, "original display topology not restored")
    if "capture and display lease released" not in read(log):
        raise RuntimeError("host cleanup not confirmed")
    if args.trace_writer:
        check_trace_writer(read(log), args.trace_writer, args.probe_slow_trace)
    wait_for(lambda: read(console).count("FRAME_PACING_TRACE saved") > saves,
             15, "receiver did not save trace")
    device_cmd(args, ["copy", "from"], ["--domain-type", "appDataContainer",
               "--domain-identifier", MOBILE, "--source", "Library/Caches/frame-pacing.csv",
               "--destination", str(output / "phone.csv")], timeout=60)
    if args.probe_receiver_hold:
        from trial_summary import receiver_hold
        print(receiver_hold(read_phone(output / "phone.csv")), flush=True)
    if args.probe_reference_loss:
        print(confirm_repair(read_phone(output / "phone.csv"), read(log)), flush=True)
    if args.demand and "verified=1 automatic=1 demand=1" not in read(log):
        raise RuntimeError("demand refresh unavailable for this hardware/mode")
    if args.receipts and "host decoder receipt" not in read(log):
        raise RuntimeError("missing negotiated decoder feedback")
    if (args.offline or args.sparse) and "vt_schedule realtime=0 verified=1" not in read(log):
        raise RuntimeError("requested VT hint not confirmed")
    if args.interval and f"interval_percent={args.interval} " not in read(log):
        raise RuntimeError("capture gate not confirmed")
    size = validate(output, schedule_file)
    if args.order or args.filler:
        from trial_summary import summarize
        blocks = summarize(output)
        policies = ("offline", "sparse") if args.sparse else ("average", "offline")
        if args.order and [b["policy"] for b in blocks] != [policies[k == "B"] for k in args.order]:
            raise ValueError("encoder order mismatch")
        if args.filler and not any(set(b.get("probes", {})) == {"even", "burst"} for b in blocks):
            raise ValueError("missing one or both filler probe arms")
    print("verified", size, "inputs and restored topology", flush=True)


def device_cmd(args, action, rest=(), timeout=10, log=None):
    cmd = ["xcrun", "devicectl", "device", *action, "--device", args.device]
    if log:
        return sp.Popen([*cmd, *rest], stdout=log, stderr=sp.STDOUT)
    result = sp.run([*cmd, "--timeout", str(timeout), *rest], capture_output=True, text=True, timeout=timeout+8)
    if result.returncode:
        raise RuntimeError(f"device {' '.join(action)} failed")
    return result.stdout


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("output", type=Path)
    p.add_argument("--tools", type=Path, required=True, help="Isolated Trial.app and workload binaries")
    p.add_argument("--device", default=os.environ.get("LOCAL_DISPLAY_DEVICE"))
    p.add_argument("--label-file", type=Path, required=True, help="Existing local peer keychain label")
    p.add_argument("--route", default="auto")
    p.add_argument("--height", type=int, nargs="+", choices=MODES, default=[1080])
    p.add_argument("--cycles", type=int, choices=range(1, 11), default=1)
    p.add_argument("--seconds", type=int, default=20)
    p.add_argument("--work", choices=STYLES + ["quick", "endurance"], default="quick")
    p.add_argument("--movie", type=Path, default=Path("target/dev/perf/motion.mp4"))
    p.add_argument("--fresh-drawables", action="store_true")
    p.add_argument("--credit-kib", type=int, choices=[512, 1024], default=512,
                   help="Mobile per-stream receive credit within the stock connection budget")
    p.add_argument("--tags", action="store_true", help="Read back guarded IDs (changes capture cost)")
    p.add_argument("--trace-writer", choices=["inline", "worker"], help="Verify trace drain and loss counters")
    p.add_argument("--probe-slow-trace", action="store_true", help="Stall host log output at encoded pull 240")
    p.add_argument("--gop", type=int, choices=[1, 2], default=1)
    p.add_argument("--geometry-clock", choices=["timer", "display"], help="Record window timer and AppKit geometry changes")
    p.add_argument("--ellipse", action="store_true", help="Continuous window motion without the two-axis pause")
    p.add_argument("--document-clock", choices=["timer", "display"], help="Guarded AppKit text-scroll tags")
    p.add_argument("--probe-receiver-hold", action="store_true", help="Dedicated build only. Pause decoder worker once")
    p.add_argument("--probe-reference-loss", action="store_true", help="Requires dedicated recovery build and --receipts")
    p.add_argument("--demand", action="store_true", help="Probe negotiated reference repair on measured encoders")
    p.add_argument("--receipts", action="store_true", help="Hold capture admission until negotiated synchronous decoder receipt")
    p.add_argument("--sparse", action="store_true",
                   help="60 s sync ceiling, VT scheduling hint off in both arms if --order is supplied")
    p.add_argument("--interval", choices=["90", "100"], help="Capture gate as a percentage of one refresh")
    arm = p.add_mutually_exclusive_group()
    arm.add_argument("--defaults", action="store_true", help="Use the current automatic sender policy")
    arm.add_argument("--offline", action="store_true", help="Use VT RealTime=false throughout")
    arm.add_argument("--filler", choices=["ABBA", "BAAB"])
    arm.add_argument("--order", choices=["ABBA", "BAAB"],
                     help="Compare VT RealTime=true vs false on one leased display, seconds per arm")
    args = p.parse_args()
    if args.probe_slow_trace and (not args.trace_writer or args.probe_reference_loss
                                  or args.probe_receiver_hold or args.order or args.filler
                                  or args.work not in ("scroll", "movement", "tags", "video")):
        p.error("use --trace-writer and one motion workload without other interventions")
    if args.probe_receiver_hold and (args.probe_reference_loss or args.order or args.filler
                                     or args.work not in ("scroll", "movement", "tags", "video")):
        p.error("use one motion workload for the receiver hold")
    if args.geometry_clock and (args.work not in ("movement", "resize") or not args.tags):
        p.error("geometry timing requires --work movement or resize and --tags")
    if args.ellipse and (not args.geometry_clock or args.work != "movement"):
        p.error("continuous trajectory requires --work movement and --geometry-clock")
    if args.document_clock and (args.work != "scroll" or not args.tags):
        p.error("document timing requires --work scroll --tags")
    if args.demand and not (args.defaults and args.receipts):
        p.error("use --demand with --defaults and --receipts")
    if args.probe_reference_loss and not (args.receipts and (args.sparse or args.demand) and not args.order):
        p.error("recovery probe requires standalone --sparse or --demand and --receipts")
    if args.sparse and (args.defaults or args.offline or args.filler or args.gop != 1):
        p.error("use --sparse alone or with --order")
    if args.defaults and (args.gop != 1 or args.interval):
        p.error("automatic policy cannot be combined with manual timing overrides")
    if args.order and (args.work not in STYLES or args.work == "static"
                       or args.gop != 1 or not 12 <= args.seconds <= 60):
        p.error("fresh-encoder comparison requires a single motion workload, 1 s GOP and 12–60 s arms")
    os.umask(0o077)
    label = args.label_file.read_text().strip()
    if (not args.device or not label or not label.isprintable() or len(label) > 256
            or len(set(args.height)) != len(args.height) or not args.movie.is_file()
            or not 10 <= args.seconds <= 330):
        p.error("missing or invalid device, label, movie, mode list or duration")
    args.tools = args.tools.resolve()
    output = args.output.resolve()
    if not output.is_relative_to(Path("target/dev/perf").resolve()):
        p.error("use a new output directory under target/dev/perf")
    sp.run(["codesign", "--verify", "--strict", args.tools / "Trial.app"], check=True)
    if "passcodeRequired: false" not in device_cmd(args, ["info", "lockState"]):
        raise RuntimeError("device locked")
    # Serialise across bundles and receivers. A second process must never
    # relaunch a phone or claim the display owned by another running trial.
    lease = (Path("target/dev/perf") / "receiver.lock").open("a")
    fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
    output.mkdir()
    console = output / "mobile.log"
    launch = ["process", "launch"]
    flags = receiver_launch(args.credit_kib, args.fresh_drawables)
    if args.probe_receiver_hold:
        flags.append("--probe-receiver-hold")
    if args.probe_reference_loss:
        flags.append("--probe-reference-loss")
    with console.open("x") as log:
        receiver = device_cmd(args, launch, flags, log=log)
        try:
            wait_for(lambda: ready(read(console), args.credit_kib),
                     20, "missing receiver instrumentation")
            for cycle in range(args.cycles):
                for height in args.height:
                    run(args, output, cycle, height, label, console)
        finally:
            if receiver.poll() is None:
                try:
                    if "passcodeRequired: false" in device_cmd(args, ["info", "lockState"]):
                        # A console attach sometimes takes a moment to detach.
                        # Retry only our own app, and only when still unlocked.
                        try:
                            device_cmd(args, launch, ["--terminate-existing", MOBILE])
                        except RuntimeError:
                            time.sleep(1)
                            if "passcodeRequired: false" not in device_cmd(args, ["info", "lockState"]):
                                raise
                            device_cmd(args, launch, ["--terminate-existing", MOBILE])
                finally:
                    stop(receiver)


if __name__ == "__main__":
    def interrupt(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupt)
    main()
