# Native macOS desktop session check

Build with `scripts/build-macos-dev-app.sh`. Launch `target/dev/Local Display.app` from a graphical login. Start an extended-display session in the app and follow its Screen Recording instructions. Test the initial explanation, native consent, optional settings link, refresh on return, and relaunch if requested. Verify that cancel, denial, and revocation prevent capture, and that receiver-only use proceeds without requesting permission. [Apple’s recording permission instructions](https://support.apple.com/guide/mac-help/mchld6aa7d23/mac)

Use the same bundle path and signing identity across runs. If the build uses an ad-hoc signature, rebuilding can require another grant.

## Prove the receiver shows the real desktop

Start a 720p, 60 Hz extended session from the app. To repeat a run after approval with the session log redirected, use a fresh log file from the repository root:

```sh
app="$PWD/target/dev/Local Display.app"
session_log="$PWD/target/dev/extended-720p60.log"
open -n -a "$app" --stderr "$session_log" --args --loopback extend 1280 720 60
tail -f "$session_log"
```

Read `display_id` from the host's **capturing desktop display** record, then run:

```sh
target/debug/macos-probe inspect-display DISPLAY_ID
target/debug/macos-probe window-on-display DISPLAY_ID --hold-seconds 60
```

The probe reports its own AppKit window moving from the primary display onto the target display. Independently verify that the receiver itself shows the blue panel and exact “Local Display · real desktop window” label, then observe that the panel disappears when the probe closes. Verify on the receiver window or its captured image so WindowServer topology and decoded-frame counters cannot stand in for viewing the video. If capturing evidence, capture only the receiver showing the dedicated test window.

Then drag a separate ordinary app such as TextEdit onto the extended desktop. Verify readable static text, continuous scrolling, window movement and a local video playing in the receiver. Double-click to toggle fullscreen, then close or stop the receiver to end the session. Check the host's **capture and display lease released** record and use the probe's `inspect-display` to confirm the old ID is no longer active. A teardown timeout, lost frame stream, or surviving display is a failure to investigate before starting the next size.

Move the pointer to the receiver's lower edge or press **Tab** to reveal its controls. **F** toggles fullscreen, **I** opens the statistics, and **Esc** exits fullscreen or dismisses the controls. **Disconnect** uses the same native window-close path as the macOS close button. The overlay reports five-second samples for scene submission rate, video bitrate, QUIC round-trip time, and skipped frames. Decode and decode-to-scene timings are available when the sample contains a new frame.

## Sustained runs and resource measurements

Run 1280×720, 1920×1080, 2560×1440, and 3840×2160 at 60 Hz where supported, using a new session for each mode. Confirm actual mode and refresh with the probe, since desktop logical size can differ from backing pixels. Repeat at 30 Hz if the requested 60 Hz mode or workload is impractical. For each mode, run at least ten minutes across static text, scrolling, window movement, and video. Record UTC start/end timestamps for each phase. Repeat connection and disconnection at least three times, confirm each display disappears, and let the process settle before comparing RSS. Repeat the default mode with host and receiver on separate Wi-Fi peers once loopback works. Record host and receiver hardware and OS, refresh rate, display and backing sizes, transport, Wi-Fi band and signal when available.

Build the native test window and generate a local motion clip for repeatable runs.

```sh
mkdir -p target/dev/perf
swiftc -O -swift-version 5 tests/performance/macos/desktop-workload.swift -o target/dev/perf/desktop-workload
ffmpeg -f lavfi -i testsrc2=size=1280x720:rate=60 -t 8 \
  -c:v h264_videotoolbox -b:v 10M -pix_fmt yuv420p target/dev/perf/motion.mp4
target/dev/perf/desktop-workload DISPLAY_ID 150 target/dev/perf/motion.mp4
```

This opens a regular AppKit window on the virtual display and runs consecutive static text, scroll, movement, and local video phases. The number sets seconds per phase. The clip plays in the window through AVFoundation. The stream captures that window through ScreenCaptureKit. Use the printed UTC phase boundaries to select complete five-second report windows. Inspect the receiver independently.

- **Frame rates and drops.** The host logs capture and encode rates, capture and encoder drops, queue depths, and send drops. The receiver logs decode rate, GPUI scene-submission rate, compressed payload bitrate, and paint drops. Drop fields can be cumulative or interval values. Compare host totals within one lease and preserve receiver interval counts. ScreenCaptureKit can deliver fewer complete frames for static content. Record static and moving results separately.
- **Latency.** Record encoder and decoder stage times, `sc_delivery_ms`, and QUIC RTT separately. The loopback capture-to-scene metric starts when the ScreenCaptureKit callback receives the frame and ends at GPUI scene submission. It uses one shared monotonic clock and excludes compositor, scan-out and event-to-capture latency. RTT measures a round trip. Measure displayed latency separately with a high-speed camera filming a changing marker on the source and receiver, or a calibrated input trigger when the source is a virtual display with no independent physical output.
- **CPU and memory.** On each peer, use `top -l 600 -s 1 -pid PID -stats pid,cpu,mem,rprvt` for one-second process samples. Record CPU and memory separately for active and idle phases. A same-process loopback sample combines the host and receiver. Use `ps -p PID -o rss=` for a separate RSS series in KiB when checking growth over repeated sessions.
- **GPU and actual presentation.** For a separate diagnostic run with the same bundle, add `--env MTL_HUD_ENABLED=1 --env MTL_HUD_LOG_ENABLED=1` to `open` before `--args`. Capture HUD records with `/usr/bin/log show --last 10m --style compact --predicate 'process == "display-desktop" AND eventMessage BEGINSWITH "metal-HUD:"'`. The HUD measures Metal GPU time and presentation intervals for its layer. Record video engine load and GPU utilization separately when the instrumentation exposes them. Use Instruments **Metal System Trace** if available for frame presentation and GPU work. Activity Monitor **Window → GPU History** is a system-wide activity indicator. Mark per-process GPU utilization unavailable when neither instrument provides it. [Metal Performance HUD](https://developer.apple.com/documentation/xcode/monitoring-your-metal-apps-graphics-performance) · [Activity Monitor GPU History](https://support.apple.com/guide/activity-monitor/view-gpu-activity-actm9329b315/mac)

Use the workload timestamps to select complete reporting windows within each phase. Keep raw process samples and traces local. Exclude startup and transitions when comparing modes, and record the length of each sampled interval.

For a separate repeat-close run, start from an idle graphical login with the built app already approved for Screen Recording. The lifecycle harness writes local process and native heap snapshots and checks that receiver views and Metal layers return to baseline after 25 cycles.

```sh
tests/performance/macos/receiver-lifecycle.sh target/dev/receiver-lifecycle-run
```

## Mirror and separate peers

For a loopback mirror check, use `--loopback mirror 1280 720 60`. The local receiver window is excluded from capture to avoid feedback. Use the same signed desktop bundle for pairing and streaming to keep the app identity consistent for Keychain and permissions. See [Building](../BUILDING.md) for the paired peer CLI. Test receiver loss, host loss, and reconnect separately over Wi-Fi. Keep diagnostics locally and omit private desktop content.
