"""Run a local extended-display trial with an already trusted Apple receiver.

Output belongs under ignored target/dev/perf. No mirror mode, test pairing,
phone unlock, clicks, typing or trust mutation. Only the explicit interaction
probe warps the Mac pointer for 12 seconds. The mobile development
build must already be installed with automatic acceptance enabled. For
--untraced, start with a normally launched or closed app. No per-frame
logging is enabled on either endpoint. The separate tagged-motion source
still records its own drawing timestamps, without any capture readback.
"""
import argparse
import ctypes
import fcntl
import json
import os
import plistlib
from pathlib import Path
import re
import signal
import subprocess as sp
import time

from gop_trial import read_events, read_phone, windows

MOBILE = "com.ryanpoelker.localdisplay.mobile"
MODES = {720: 1280, 1080: 1920, 1440: 2560, 1200: 1600, 1536: 2048, 2048: 2732}
MIX = [("static", 20), ("scroll", 65), ("movement", 45), ("video", 145), ("tags", 85)]
STYLES = [s for s, _ in MIX] + ["resize"]
NEGOTIATION = re.compile(
    r"capturing desktop display display_id=(\d+) kind=Extend.*?width: (\d+), "
    r"height: (\d+), refresh_millihertz: 60000.*?separate_cursor=(true|false)\b")


def online(require_idle=False):
    cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    ids, count = (ctypes.c_uint32 * 64)(), ctypes.c_uint32()
    if cg.CGGetOnlineDisplayList(len(ids), ids, ctypes.byref(count)) or count.value == len(ids):
        raise RuntimeError("unable to enumerate display topology")
    # Match the native virtual display lease guard, but fail before even
    # activating a receiver when another extended session owns the display.
    if require_idle and any(cg.CGDisplayVendorNumber(i) == 0xF405 and cg.CGDisplayModelNumber(i) == 1
                            for i in ids[:count.value]):
        raise RuntimeError("Local Display virtual display already online")
    return set(ids[:count.value])


def seam_samples(host, remote):
    """Straddle both ends and the midpoint of the shared logical edge."""
    a, b, w, h = host
    x, y, width, height = remote
    for axis, left, right, lo, hi, low_name, high_name in [
            (0, x+width == a, x == a+w, max(b, y), min(b+h, y+height), "left", "right"),
            (1, y+height == b, y == b+h, max(a, x), min(a+w, x+width), "above", "below")]:
        if not (left or right) or hi <= lo:
            continue
        boundary = host[axis] + (0 if left else host[axis+2])
        step = -0.5 if left else 0.5
        def pair(offset):
            return tuple((offset, n) if axis else (n, offset)
                         for n in (boundary-step, boundary+step))
        return low_name if left else high_name, [pair(v) for v in (lo+.5, (lo+hi)/2, hi-.5)]
    raise ValueError("no unambiguous shared display edge")


def verify_seam(display, origin, height, scale=None):
    """Independent Quartz hit test. No cursor warp, input event or screenshot."""
    class Point(ctypes.Structure):
        _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]

    class Bounds(ctypes.Structure):
        _fields_ = [(key, ctypes.c_double) for key in ("x", "y", "w", "h")]

    cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    cg.CGDisplayBounds.restype = Bounds
    cg.CGMainDisplayID.restype = ctypes.c_uint32
    main = cg.CGMainDisplayID()
    if online() != {main, display} or main == display:
        raise RuntimeError("unexpected monitor during placement")
    def rect(d):
        r = cg.CGDisplayBounds(ctypes.c_uint32(d))
        return r.x, r.y, r.w, r.h
    remote = rect(display)
    if scale is None:
        scale = 2 if height == 2048 else 1
    if remote != (*origin, MODES[height] / scale, height / scale):
        raise RuntimeError("incorrect live desktop bounds or pixel scale")
    side, pairs = seam_samples(rect(main), remote)
    ids, count = (ctypes.c_uint32 * 2)(), ctypes.c_uint32()
    for pair in pairs:
        for point, expected in zip(pair, (main, display)):
            if (cg.CGGetDisplaysWithPoint(Point(*point), len(ids), ids, ctypes.byref(count))
                    or count.value != 1 or ids[0] != expected):
                raise RuntimeError(f"unexpected Quartz cursor region at {side} edge")
    return side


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


def stop_trial(exe, pid):
    # LaunchServices can start the ordinary GUI at the same path. Never
    # signal an unrelated instance, even if the trial failed to launch.
    if not pid or host_pid(exe) != pid:
        return
    command = sp.run(["ps", "-ww", "-p", str(pid), "-o", "command="],
                     capture_output=True, text=True, timeout=2)
    if command.returncode:
        return
    if not command.stdout.startswith(f"{exe} --trial-offer "):
        raise RuntimeError("not the signed trial process, refusing to terminate it")
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


def verify_display(info, before, current, height, separate_cursor=True):
    display, w, h = map(int, info.groups()[:3])
    if (info.group(4) == "true") != separate_cursor:
        raise RuntimeError("unexpected negotiated cursor policy")
    if ((w, h) != (MODES[height], height) or display in before
            or current != before | {display}):
        raise RuntimeError("unexpected topology or negotiated mode")
    return str(display)


def check_pointer_trial(args):
    if args.work != "interaction":
        if args.drive_pointer or args.settle_seconds is not None:
            raise ValueError("cursor probe options require --work interaction")
        return
    if (not args.drive_pointer or not args.drive_pointer.is_file() or not args.expect_interface
            or not (args.defaults or args.untraced) or args.cycles != 1 or len(args.height) != 1):
        raise ValueError("interaction requires --drive-pointer, --expect-interface, "
                         "one cycle, one mode and --defaults or --untraced")
    if args.settle_seconds is not None and not 8 <= args.settle_seconds <= 120:
        raise ValueError("interaction pre-roll must be 8–120 seconds")


def schedule(args):
    if args.work == "interaction":
        return [("static", args.settle_seconds or 8), ("pointer", 16)] + [
            (s, args.seconds) for s in ("scroll", "movement", "video", "tags")]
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


def check_untraced(args):
    # Keep this path equivalent to an ordinary launch. Traced trials still
    # allow --defaults plus explicitly requested diagnostic interventions.
    if args.already_open and not args.untraced:
        raise ValueError("--already-open requires --untraced")
    if not args.untraced:
        return
    if (args.trace_writer or args.tags or args.order or args.filler or args.demand
            or args.receipts or args.offline or args.sparse or args.fresh_drawables
            or args.credit_kib != 512 or args.gop != 1 or args.interval
            or args.geometry_clock or args.document_clock or args.probe_idle_loss
            or args.probe_reference_loss or args.probe_decoder_restart
            or args.probe_receiver_hold or args.probe_slow_trace):
        raise ValueError("--untraced requires ordinary sender and receiver settings")


def ordinary_environment():
    # Keep route hints, experiment knobs and devicectl child overrides out of
    # both endpoints. The receiver gets neither arguments nor a console attach.
    return {k: v for k, v in os.environ.items()
            if not k.startswith(("LOCAL_DISPLAY_", "DEVICECTL_CHILD_")) and k != "RUST_LOG"}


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


def console_lock_flag(sessions):
    # An absent flag is not evidence of an unlocked desktop.
    flags = [s.get("CGSSessionScreenIsLocked") for s in sessions
             if isinstance(s, dict) and s.get("kCGSSessionOnConsoleKey") is True]
    if len(flags) != 1 or not isinstance(flags[0], bool):
        return "unknown"
    return "yes" if flags[0] else "no"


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
    try:
        root = plistlib.loads(sp.check_output(["ioreg", "-n", "Root", "-d", "1", "-a"], timeout=2))
        locked = console_lock_flag(root.get("IOConsoleUsers", []))
    except (OSError, sp.SubprocessError, plistlib.InvalidFileException, AttributeError, TypeError):
        locked = "unknown"
    no_warning = "No thermal warning level has been recorded" in power
    print(time.monotonic(), f"gpu_percent={gpu[0] if len(gpu) == 1 else 'unknown'}",
          f"console_lock={locked}",
          f"no_thermal_warning={'yes' if no_warning else 'unknown'}", file=file, flush=True)


def exercise(args, output, display, pid, schedule_file):
    executable = args.bundle / "Contents/MacOS/display-desktop"
    server = sp.check_output(["pgrep", "-x", "WindowServer"], text=True).split()[0]
    deadline = time.monotonic()
    next_sample = deadline
    seams = []
    with (output / "monitor").open("x") as monitor, (output / "environment").open("x") as environment:
        for i, (style, length) in enumerate(schedule(args)):
            start, deadline = deadline, deadline + length
            print("block", i, style, start, deadline, time.monotonic(), file=schedule_file, flush=True)
            print(output.name, style, length, flush=True)
            workload = "static" if style == "pointer" else style
            cmd = ([args.tools / "tagged-motion", display, str(length + 3)] if style == "tags"
                   else [args.tools / "desktop-workload", display, str(length + 3), args.movie, workload])
            with (output / f"{i}-{style}.log").open("x") as source:
                env = ordinary_environment() if args.untraced else None
                if args.probe_idle_loss:
                    env = dict(os.environ, LOCAL_DISPLAY_IDLE_STEP="1")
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
                elif args.ellipse and style == "movement":
                    env = dict(env if env is not None else os.environ, LOCAL_DISPLAY_ELLIPSE="1")
                    print("trajectory=ellipse", file=source, flush=True)
                child = sp.Popen(cmd, stdout=source, stderr=sp.STDOUT, env=env)
                try:
                    if style == "pointer":
                        time.sleep(max(0, start + 2 - time.monotonic()))
                        if child.poll() is not None or host_pid(executable) != pid:
                            raise RuntimeError("fixture stopped before cursor trial")
                        with (output / "pointer.log").open("x") as pointer:
                            sp.run([args.drive_pointer, display, "--drive"], stdout=pointer, stderr=pointer,
                                   check=True, timeout=16)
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
                        wake = min(deadline, time.monotonic() + 5)
                        if args.verify_placement:
                            while time.monotonic() < wake:
                                matches = re.findall(r"placement trial (moved|complete|restored) x=(-?\d+) y=(-?\d+)",
                                                     read(output / "host.log"))
                                if len(matches) > len(seams):
                                    action, x, y = matches[len(seams)]
                                    side = verify_seam(int(display), (int(x), int(y)), args.height[0])
                                    seams.append((action, side))
                                    print("Quartz boundary", action, side, flush=True)
                                time.sleep(.1)
                        else:
                            time.sleep(max(0, wake - time.monotonic()))
                finally:
                    stop(child)
        print("finished", time.monotonic(), file=schedule_file, flush=True)
    if args.verify_placement:
        expected = ([("moved", edge) for edge in ("left", "above", "right", "below")]
                    + [("complete", "right")] if output.name.startswith("run-0-")
                    else [("restored", "right")])
        if seams != expected:
            raise RuntimeError("missing independent Quartz boundary checks")


def check_trace_writer(log, writer, probe):
    if (log.count(f"trial_trace writer={writer}\n") != 1
            or log.count("trial_trace complete lost=0\n") != 1
            or log.count("trial_trace injected_pull=240\n") != int(probe)):
        raise ValueError("incomplete trace, unexpected writer or unverified logging delay")


def validate(output, schedule_file, require_tags=False):
    blocks = windows(read(schedule_file), 2)
    with (output / "host.log").open(errors="replace") as f:
        _, _, pulled, written = read_events(f)
    frames = read_phone(output / "phone.csv")
    if (not frames or any(f.capture not in written or f.capture not in pulled for f in frames)
            or any(f.recording == 1 for f in frames)):
        raise ValueError("missing, stale, unmatched or screen-recorded trace")
    if require_tags:
        from capture_matrix import parse_tags
        with (output / "host.log").open() as f:
            tags = parse_tags(f)
        if any(frame.capture not in tags for frame in frames):
            raise ValueError("missing capture tags, check instrumented host build")
    for task, left, right in blocks:
        if task == "static" or (task == "pointer" and "separate_cursor=true" in read(output / "host.log")):
            continue
        if not any(
                left <= f.capture < right and "presented_us" in f.times for f in frames):
            raise ValueError(f"no drawable samples in {task}")
    return len(frames)


def untraced_summary(output, schedule_file, expect_recovery=False):
    """Validate low-frequency control reports without inventing drawable statistics."""
    from trial_summary import resources
    blocks = windows(read(schedule_file), 0)
    duration = (blocks[-1][2] - blocks[0][1]) / 1e9
    log = read(output / "host.log")
    if (len(NEGOTIATION.findall(log)) != 1
            or any(marker in log for marker in ("trial_trace ", "host pulled encoded frame ",
                                                 "host wrote media frame ", "host decoder receipt ",
                                                 "gop_trial ", "demand=1"))):
        raise ValueError("unexpected session count, policy or per-frame trace")
    if expect_recovery:
        if "separate_cursor=true" not in log or "initial_encoder=" not in log or not demand_prepared(log):
            raise ValueError("automatic recovery policy was not active")
    elif "separate_cursor=false" not in log or "decoder_feedback=true" in log:
        raise ValueError("expected ordinary legacy policy")
    settings = re.findall(r"macOS sender settings interval_percent=(\d+) send_queue_capacity=(\d+)", log)
    if len(settings) != 1:
        raise ValueError("missing or ambiguous sender settings")
    stats = resources(output)
    samples = [line for line in log.splitlines() if "remote receiver statistics " in line]
    elapsed = [int(sec) for line in samples for sec in re.findall(r"elapsed_secs: (\d+)", line)]
    # Reports are sampled every five seconds. The remote sample may lag by
    # one interval. Never subtract the two devices' monotonic timestamps.
    if (not elapsed or elapsed[0] > 10 or elapsed[-1] < duration - 5
            or any(not 0 < b-a <= 15 for a, b in zip(elapsed, elapsed[1:]))
            or len(samples) != len(elapsed) or len(samples) < duration / 5 * .9
            or stats.get("receiver_mib", {}).get("n") != len(samples)
            or stats.get("host_mib", {}).get("n", 0) < duration / 5 * .9):
        raise ValueError("incomplete or stale receiver statistics or missing RSS coverage")
    if (any("hardware_decoder: Some(true)" not in line for line in samples)
            or (any(style != "static" for style, _, _ in blocks)
                and not re.search(r"presented_millifps: [1-9]", log))):
        raise ValueError("missing hardware decode or scene submission evidence")
    env = read(output / "environment")
    locks = re.findall(r"\bconsole_lock=(yes|no)\b", env)
    return dict(seconds=round(duration, 2), receiver_last_seconds=elapsed[-1], recovery=expect_recovery,
                interval_percent=int(settings[0][0]), send_queue_capacity=int(settings[0][1]),
                host_no_thermal_warning=env.count("no_thermal_warning=yes"),
                host_locked_samples=locks.count("yes") if locks else None,
                host_environment_samples=len(env.splitlines()), resources=stats)


def confirm_idle_repair(frames, host_log, step_ns):
    # Only the failed picture and its repair share a timestamp. Reject runs
    # where the desktop changed again before repair or the wrong input failed.
    faults = [i for i, f in enumerate(frames) if "decoded_us" not in f.times]
    if len(faults) != 1 or not 0 < faults[0] < len(frames) - 1:
        raise ValueError("missing stationary intervention")
    i = faults[0]
    prior, failed, repair = frames[i-1:i+2]
    events = re.findall(r"host decoder receipt frame_id=(\d+) sync=(true|false) outcome=(\w+)", host_log)
    if (not repair.keyframe or failed.capture - prior.capture < 1_000_000_000
            or not 0 <= failed.capture - step_ns <= 250_000_000
            or repair.capture != failed.capture or "presented_us" not in prior.times
            or "decode_start_us" not in failed.times or "render_failed_us" in repair.times
            or sum(e[2] == "RequestSync" for e in events) != 1
            or events[i:i+2] != [(str(failed.capture), str(failed.keyframe).lower(), "RequestSync"),
                                 (str(failed.capture), "true", "Decoded")]):
        raise ValueError("missing stationary sync replay")
    # An explicit zero Metal presentation timestamp occurs on some idle
    # surfaces. Report decoded repair separately. Never substitute submission
    # or completion time, or accept an incomplete trace as an explicit zero.
    start = failed.times["decode_start_us"]
    decoded = repair.times["decoded_us"]
    shown = repair.times.get("presented_us")
    if (decoded <= start or (shown is not None and shown < decoded)
            or ("skipped" in repair.times) != (shown is None)
            or (shown is None and not decoded <= repair.times.get("submit_us", -1)
                <= repair.times.get("completion_us", -1))):
        raise ValueError("invalid or missing stationary presentation outcome")
    return dict(repair_bytes=repair.size, failure_to_decode_ms=(decoded-start)/1000,
                presentation_confirmed=shown is not None,
                failure_to_draw_ms=None if shown is None else (shown-start)/1000)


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


def sender_environment(args, output):
    if args.untraced:
        return {}
    env = dict(RUST_LOG="info,display_desktop::session::host=trace,display_desktop::session::burst_trial=trace",
               LOCAL_DISPLAY_GOP_TRIAL_START=str(output / "untriggered"),
               LOCAL_DISPLAY_GOP_SESSION_SECONDS=str(args.gop),
               LOCAL_DISPLAY_INDEPENDENT_CURSOR="1")
    if args.work == "interaction" and not args.embedded:
        env["RUST_LOG"] += ",display_desktop::session::cursor=trace"
    if args.embedded:
        env["LOCAL_DISPLAY_INDEPENDENT_CURSOR"] = "0"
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
    if getattr(args, "load_order", None):
        env["LOCAL_DISPLAY_FILLER_ORDER"] = "load-" + args.load_order
    if args.tags:
        env["LOCAL_DISPLAY_CAPTURE_TAGS"] = "1"
    if args.trace_writer:
        env["LOCAL_DISPLAY_TRIAL_TRACE"] = args.trace_writer
        env["LOCAL_DISPLAY_TRIAL_DELAY_LOG"] = str(int(args.probe_slow_trace))
    return env


def demand_prepared(log):
    # With an ordinary signed debug host, require the actual prepared
    # driver properties. A requested policy can fall back before capture.
    prepared = [line for line in log.splitlines() if "initial_encoder=" in line]
    if not prepared:
        return "verified=1 automatic=1 demand=1" in log
    return (len(prepared) == 1 and "decoder_feedback=true" in log
            and all(s in prepared[0] for s in (
                "real_time: Some(false)", "reordering: Some(false)",
                "sync_frames: Some(18000)", "sync_seconds: Some(0)")))


def verify_placement(log, first=None):
    """Reject a disconnected capture or a restore without independent readback."""
    stage = "complete" if first is None else "restored"
    proof = " notified=true" if first is None else " changed=true"
    marker = "placement trial " + stage
    results = re.findall(marker + r" x=(-?\d+) y=(-?\d+)" + proof + r"\b", log)
    if ("placement trial failed" in log or log.count(marker) != 1 or len(results) != 1
            or log.count("placement trial moved") != (4 if first is None else 0)
            or (first is not None and results[0] != first)):
        raise ValueError("incomplete or mismatched live display arrangement")
    after = log.split(marker, 1)[1]
    if not re.search(r"remote receiver statistics .*?presented_millifps: [1-9]", after):
        raise ValueError("no scene submissions after display movement")
    return results[0]


def wifi_media_bytes(rows, interface, port):
    """Check the media socket itself. Developer pairing can add a second IP path."""
    sockets = [line.split(",") for line in rows.splitlines()
               if line.startswith(f"udp4 *:{port}<->*:*,")]
    if (len(sockets) != 1 or len(sockets[0]) < 4 or sockets[0][1] != interface
            or not sockets[0][3].isdigit() or int(sockets[0][3]) == 0):
        raise RuntimeError("could not verify outgoing media on the requested interface")
    return int(sockets[0][3])


def wifi_interface():
    ports = sp.check_output(["networksetup", "-listallhardwareports"], text=True, timeout=5)
    wifi = re.findall(r"^Hardware Port: Wi-Fi\nDevice: (\w+)$", ports, re.MULTILINE)
    if len(wifi) != 1:
        raise RuntimeError("could not identify one Wi-Fi interface")
    return wifi[0]


def sample_wifi(pid, log, interface):
    match = re.search(r"host is ready for its paired receiver address=0\.0\.0\.0:(\d+)", read(log))
    if not match:
        raise RuntimeError("could not identify the host media port")
    rows = sp.check_output(["nettop", "-m", "udp", "-p", str(pid), "-L", "1", "-n",
                            "-J", "interface,bytes_in,bytes_out"], text=True, timeout=5)
    return wifi_media_bytes(rows, interface, int(match[1]))


def run(args, directory, cycle, height, label, console, receiver_pid=None):
    stem = f"run-{cycle}-{height}"
    output = directory / stem
    output.mkdir()
    log = output / "host.log"
    schedule_file = directory / (stem + ".log")
    bundle = args.bundle
    exe = bundle / "Contents/MacOS/display-desktop"
    if host_pid(exe):
        raise RuntimeError("trial app already running")
    before = online(require_idle=True)
    saves = read(console).count("FRAME_PACING_TRACE saved")
    cmd = ["open", "-n", "-g", "-a", str(bundle), "--stderr", str(log)]
    for key, value in sender_environment(args, output).items():
        cmd += ["--env", f"{key}={value}"]
    if args.verify_placement:
        cmd += ["--env", f"LOCAL_DISPLAY_TRIAL_LAYOUT={directory / 'layout-probe'}"]
    pid = None
    log.touch(mode=0o600, exist_ok=False)
    try:
        route = args.route
        interface = args.expect_interface
        if args.verify_wifi:
            interface = wifi_interface()
            route = f"auto-lan:{interface}"
        if sp.call(cmd + ["--args", "--trial-offer", route, label, "extend",
                          str(MODES[height]), str(height), "60"],
                   env=ordinary_environment() if args.untraced else None):
            raise RuntimeError("LaunchServices rejected trial")
        pid = wait_for(lambda: host_pid(exe), 8, "host launch failed")
        def negotiated():
            if host_pid(exe) != pid:
                raise RuntimeError("trial exited before negotiation, check private host.log")
            return NEGOTIATION.search(read(log))
        info = wait_for(negotiated, 42, "no negotiated extended display")
        display = verify_display(info, before, online(), height,
                                 separate_cursor=args.expect_recovery or not (args.untraced or args.embedded))
        with (output / "topology.log").open("x") as topo:
            sp.run(["target/debug/macos-probe", "inspect-display", display],
                   stdout=topo, stderr=topo, check=True)
        if f"{MODES[height]}x{height} at 60 Hz, mirror=no" not in read(output / "topology.log"):
            raise RuntimeError("unexpected active display mode")
        if args.untraced:
            wait_for(lambda: "remote receiver statistics " in read(log),
                     18, "no receiver control reports")
        else:
            wait_for(lambda: read(console).count("FRAME_PACING_TRACE start") > saves,
                     6, "receiver did not start tracing")
        if interface:
            sent = sample_wifi(pid, log, interface)
        with schedule_file.open("x") as f:
            exercise(args, output, display, pid, f)
        if interface:
            end_sent = sample_wifi(pid, log, interface)
            if end_sent <= sent:
                raise RuntimeError("no consistent media path across workload")
            (output / "interface").write_text(f"{interface} {end_sent - sent}\n")
    finally:
        stop_trial(exe, pid)
        wait_for(lambda: not host_pid(exe), 12, "trial host still running")
        wait_for(lambda: online() == before, 8, "original display topology not restored")
    if "capture and display lease released" not in read(log):
        raise RuntimeError("host cleanup not confirmed")
    if args.untraced:
        summary = untraced_summary(output, schedule_file, args.expect_recovery)
        if args.verify_wifi:
            summary.update(wifi_interface=interface, wifi_socket_bytes=end_sent - sent)
        if args.verify_placement:
            first = verify_placement(read(directory / f"run-0-{height}" / "host.log")) if cycle else None
            summary["verified_placement"] = verify_placement(read(log), first)
        current = mobile_pid(args) if receiver_pid else None
        summary["same_receiver_pid_since_launch"] = current == receiver_pid if current else None
        (output / "untraced.json").write_text(json.dumps(summary, indent=2, allow_nan=False) + "\n")
        if current and current != receiver_pid:
            raise RuntimeError("receiver restarted during repeated-session measurement")
        print("verified receiver reports and restored topology", summary, flush=True)
        return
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
    if args.probe_idle_loss:
        steps = re.findall(r"idle_step_ns=(\d+)", read(output / "0-static.log"))
        if len(steps) != 1:
            raise RuntimeError("missing unique stationary update")
        print(confirm_idle_repair(read_phone(output / "phone.csv"), read(log), int(steps[0])), flush=True)
    if args.probe_decoder_restart and "FRAME_PACING_TRACE decoder_restart input=240" not in read(console):
        raise RuntimeError("missing decoder restart marker")
    if args.probe_reference_loss or args.probe_decoder_restart:
        print(confirm_repair(read_phone(output / "phone.csv"), read(log)), flush=True)
    if args.demand and not demand_prepared(read(log)):
        raise RuntimeError("demand refresh unavailable for this hardware/mode")
    if args.receipts and "host decoder receipt" not in read(log):
        raise RuntimeError("missing negotiated decoder feedback")
    if (args.offline or args.sparse) and "vt_schedule realtime=0 verified=1" not in read(log):
        raise RuntimeError("requested VT hint not confirmed")
    if args.interval and f"interval_percent={args.interval} " not in read(log):
        raise RuntimeError("capture gate not confirmed")
    size = validate(output, schedule_file, require_tags=args.tags)
    if args.load_order:
        from load_probe import pressure_blocks
        pressure_blocks(output, args.load_order)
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
    result = sp.run([*cmd, "--timeout", str(timeout), *rest], capture_output=True, text=True,
                    timeout=timeout+8, env=ordinary_environment() if args.untraced else None)
    if result.returncode:
        raise RuntimeError(f"device {' '.join(action)} failed")
    return result.stdout


def mobile_pid(args):
    # devicectl lacks a process RSS column. Across repeated sessions verify
    # continuity when available, then use the next session's in-band RSS.
    # Don't persist process inventory or confuse missing tooling with proof.
    try:
        data = device_cmd(args, ["info", "processes"], ["--search", "Display", "--json-output", "-"])
        rows = json.loads(data)["result"]["runningProcesses"]
        ids = [row["processIdentifier"] for row in rows
               if row.get("executable", "").replace("%20", " ").endswith("/Local Display.app/Local Display")]
        if len(ids) == 1 and isinstance(ids[0], int) and ids[0] > 0:
            return ids[0]
    except (KeyError, ValueError, RuntimeError, sp.SubprocessError):
        pass
    return None


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("output", type=Path)
    p.add_argument("--tools", type=Path, required=True, help="Isolated Trial.app and workload binaries")
    p.add_argument("--dev-bundle", action="store_true",
                   help="Qualify the signed target/dev/Local Display Dev.app in place. Quit the GUI first.")
    p.add_argument("--device", default=os.environ.get("LOCAL_DISPLAY_DEVICE"))
    p.add_argument("--embedded", action="store_true",
                   help="Trace the ordinary embedded cursor path without decoder feedback")
    p.add_argument("--untraced", action="store_true",
                   help="Use ordinary streaming defaults and 5 s control statistics without frame tracing")
    p.add_argument("--expect-recovery", action="store_true",
                   help="Verify automatic feedback and prepared long GOP without forcing either (--untraced)")
    p.add_argument("--already-open", action="store_true",
                   help="LAN only, no device launch. Requires a foreground ordinary receiver (--untraced)")
    p.add_argument("--label-file", type=Path, required=True, help="Existing local peer keychain label")
    p.add_argument("--route", default="auto")
    p.add_argument("--verify-wifi", action="store_true",
                   help="Discover a private IPv4 LAN route and verify the Mac media socket "
                        "uses Wi-Fi before and after the untraced workload.")
    p.add_argument("--height", type=int, nargs="+", choices=MODES, default=[1080])
    p.add_argument("--verify-placement", action="store_true",
                   help="Exercise four real GPUI model moves and restore on a new signed host. "
                        "Use --untraced --cycles 2 --work scroll --seconds 25 and one mode.")
    p.add_argument("--cycles", type=int, choices=range(1, 11), default=1)
    p.add_argument("--seconds", type=int, default=20)
    p.add_argument("--work", choices=STYLES + ["quick", "endurance", "interaction"], default="quick")
    p.add_argument("--drive-pointer", type=Path,
                   help="Explicit opt-in for interaction only. Path to compiled cursor-motion.swift. "
                        "Moves the Mac pointer on the extension for 12 seconds.")
    p.add_argument("--settle-seconds", type=int, help="Static lead-in before pointer motion (8–120 s)")
    p.add_argument("--expect-interface", help="Verify the actual media interface without overriding discovery")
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
    p.add_argument("--probe-idle-loss", action="store_true", help="Withhold the final changed desktop picture")
    p.add_argument("--probe-decoder-restart", action="store_true", help="Exercise decoder teardown in a recovery build")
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
    p.add_argument("--load-order", choices=["ABBA", "BAAB"],
                   help="Alternate 5 s blocks of normal and padded media at fixed quality")
    arm.add_argument("--order", choices=["ABBA", "BAAB"],
                     help="Compare VT RealTime=true vs false on one leased display, seconds per arm")
    args = p.parse_args()
    if args.load_order and (not args.demand or args.seconds < 45 or args.work not in ("scroll", "movement", "tags", "video")
                            or args.probe_slow_trace or args.probe_decoder_restart or args.probe_receiver_hold
                            or args.probe_reference_loss or args.tags or args.untraced):
        p.error("load comparison requires traced --defaults --receipts --demand, one continuous workload >=45s, no fault injection")
    if args.expect_interface and args.verify_wifi:
        p.error("select one interface check")
    if args.verify_wifi and (not args.untraced or args.route != "auto"):
        p.error("Wi-Fi verification requires untraced automatic discovery")
    try:
        check_pointer_trial(args)
        check_untraced(args)
        if args.expect_recovery and not args.untraced:
            p.error("--expect-recovery requires --untraced")
    except ValueError as error:
        p.error(str(error))
    if args.probe_slow_trace and (not args.trace_writer or args.probe_reference_loss or args.probe_decoder_restart
                                  or args.probe_receiver_hold or args.order or args.filler
                                  or args.work not in ("scroll", "movement", "tags", "video")):
        p.error("use --trace-writer and one motion workload without other interventions")
    if args.probe_receiver_hold and (args.probe_reference_loss or args.probe_decoder_restart or args.order or args.filler
                                     or args.work not in ("scroll", "movement", "tags", "video")):
        p.error("use one motion workload for the receiver hold")
    if args.geometry_clock and (args.work not in ("movement", "resize") or not args.tags):
        p.error("geometry timing requires --work movement or resize and --tags")
    if args.embedded and (not args.defaults or args.receipts or args.untraced):
        p.error("--embedded requires --defaults without --receipts or --untraced")
    if args.verify_placement and (not args.untraced or args.cycles < 2 or len(args.height) != 1
                                  or args.work != "scroll" or args.seconds < 25):
        p.error("placement requires --untraced, one mode and at least two 25s scroll cycles")
    if args.ellipse and args.work not in ("movement", "quick", "endurance", "interaction"):
        p.error("continuous trajectory requires a workload containing movement")
    if args.document_clock and (args.work != "scroll" or not args.tags):
        p.error("document timing requires --work scroll --tags")
    if args.demand and not (args.defaults and args.receipts):
        p.error("use --demand with --defaults and --receipts")
    if args.probe_idle_loss and (not args.demand or args.work != "static" or
                                 args.probe_reference_loss or args.probe_decoder_restart):
        p.error("idle repair requires a standalone static workload with --demand")
    if args.probe_reference_loss and args.probe_decoder_restart:
        p.error("only one decoder fault per session")
    if (args.probe_reference_loss or args.probe_decoder_restart) and not (args.receipts and (args.sparse or args.demand) and not args.order):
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
    if ((not args.device and not args.already_open) or not label or not label.isprintable() or len(label) > 256
            or len(set(args.height)) != len(args.height) or not args.movie.is_file()
            or not 10 <= args.seconds <= 330):
        p.error("missing or invalid device, label, movie, mode list or duration")
    args.tools = args.tools.resolve()
    output = args.output.resolve()
    if not output.is_relative_to(Path("target/dev/perf").resolve()):
        p.error("use a new output directory under target/dev/perf")
    args.bundle = (Path("target/dev/Local Display Dev.app").resolve() if args.dev_bundle
                   else (args.tools / "Trial.app").resolve())
    sp.run(["codesign", "--verify", "--strict", args.bundle], check=True)
    if host_pid(args.bundle / "Contents/MacOS/display-desktop"):
        p.error("host application is already running")
    if not args.already_open and "passcodeRequired: false" not in device_cmd(args, ["info", "lockState"]):
        raise RuntimeError("device locked")
    # Serialise across bundles and receivers. A second process must never
    # relaunch a phone or claim the display owned by another running trial.
    lease = (Path("target/dev/perf") / "receiver.lock").open("a")
    fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
    online(require_idle=True)
    output.mkdir()
    if args.verify_placement:
        (output / "layout-probe").mkdir()
    console = output / "mobile.log"
    launch = ["process", "launch"]
    if args.untraced:
        # Activate once without killing a running app. Keep the same receiver
        # process warm across reconnects so retained resources remain visible.
        receiver_pid = None
        if not args.already_open:
            device_cmd(args, launch, [MOBILE])
            receiver_pid = mobile_pid(args)
        for cycle in range(args.cycles):
            for height in args.height:
                run(args, output, cycle, height, label, console, receiver_pid)
        return
    flags = receiver_launch(args.credit_kib, args.fresh_drawables)
    if args.probe_receiver_hold:
        flags.append("--probe-receiver-hold")
    if args.probe_idle_loss:
        flags.append("--probe-idle-loss")
    if args.probe_decoder_restart:
        flags.append("--probe-decoder-restart")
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
