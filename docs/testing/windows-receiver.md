# Mac-to-Windows Wi-Fi testing

Replace `MAC_LAN_IP` in the commands below with the Mac host's current LAN IPv4 address.

For the next qualification use a fresh native Windows x64 build and the signed Mac development app. Pair the development app separately and use its own Screen Recording grant. Public Windows ZIPs are historical previews. Preview.4 is an unpublished diagnostics reference. The Dell Precision 3590 preview.3 result is recorded in the test log. [Native build and packaging](../WINDOWS.md) · [Prior test results](test-results.md#physical-mac-to-windows-wi-fi)

## Physical receiver regression test

Use the same Windows laptop and network as the previous test when available. Record the physical receiver refresh rate in Windows display settings. Keep the laptop plugged in and the receiver window visible. Use the same window size and power profile across runs.

1. Place the native `windows-probe.exe` and `scripts/bench-windows-receiver.cmd` in a local test folder. Use `scripts/build-receiver-bench-fixtures.sh` on the Mac to generate synthetic clips and copy them into that folder's `bench` subfolder. If using the earlier diagnostic ZIP as a control, extract its complete contents. In Command Prompt, run `bench-windows-receiver.cmd 720`, then `bench-windows-receiver.cmd 1080`. Keep each visual probe in the foreground until it closes. Each run saves a `receiver-bench-*.diag` report locally.
2. Compare **decode**, **render** and **combined** against the 60 FPS target. The first two measure unpaced capacity and the combined run feeds 60 FPS input. Decode reads a local file into the hardware MFT and drains output without opening a window or presenting. Render presents a generated surface. Combined uses the same local fixture, decoder and Direct3D renderer. A slower combined run with healthy independent stages points to contention or coupling. Record failed transforms and write down which stage failed. The optional `--poll-1ms` on the combined command compares 1 ms and 8 ms polling requests. Use the measured wake gaps to see what Windows actually delivered.
3. Each run repeats the tests with basic timing. Compare these passes before attributing a difference to diagnostics. Detailed timing collects stage distributions and polls DXGI frame statistics. Basic timing retains frame totals but skips distributions and the DXGI query. Keep per-frame tracing off.
4. Run the network-only check below. Then run the real desktop session at 720p/60 before 1080p/60. Compare separate cursor movement, scrolling, window dragging, and a moving video case. Use the same content and durations for each retest. Do 1440p only after capturing usable 720p and 1080p evidence.
5. After testing, export the latest report through **Settings → Diagnostics** on the Mac. On Windows, use **Open Log Folder** in Diagnostics for `local-display.log`, and share the benchmark `.diag` files separately. If the log folder cannot be opened from the app, paste `%LOCALAPPDATA%\Local Display\data\logs` into File Explorer's address bar. The extracted ZIP folder and the log folder are separate.

### Network-only test

Quit any `--bench-transport` processes from previous tests. On each computer run its Local Display executable with `--pair list` to find the local label for the other computer. This test still requires an established trusted pair. It sends numbered synthetic frames over the same authenticated QUIC media framing used in a live session. It creates no displays or capture sessions.

On the Mac, open Terminal and run the signed bundle executable. Replace the example IP with the Mac’s Wi-Fi address and `windows` with the Windows peer’s label on the Mac.

```sh
LD_EXE="$PWD/target/dev/Local Display Dev.app/Contents/MacOS/display-desktop"
"$LD_EXE" --bench-transport listen MAC_LAN_IP:45821 windows 8
```

In the extracted folder on Windows, use Command Prompt and the Mac peer’s local label to start receiving.

```bat
start "" /b /wait display-desktop.exe --bench-transport receive MAC_LAN_IP:45821 mac > transport-8mbps.diag 2>&1
```

Repeat at 14 Mbps, and at 24 Mbps when needed. The rate applies to the sender command. Each run schedules 900 synthetic frames in 15 seconds. Reports include delivery cadence, pacing lateness, QUIC write wait and estimated enqueue-to-read age bounds from a short clock exchange. They also state the clock uncertainty. These are transport measurements. The fixture stream does not reproduce live H.264 keyframe bursts, and enqueue-to-read age excludes capture, decoding and scan-out.

### Reproduce the retained-frame symptom first

On the Dell, run the matched VideoToolbox pair below. The commands feed 13 frames, pause input for eight seconds while polling the decoder, then resume. Both clips contain identical encoded pictures. The second adds explicit SPS limits of zero reordered pictures and one decoded picture of buffering. This only affects the offline fixture.

```bat
windows-probe.exe --bench combined 1280 720 60 15 bench\vt-720p60-original.h264 --startup-gap > vt-original.diag 2>&1
windows-probe.exe --bench combined 1280 720 60 15 bench\vt-720p60-low-reorder.h264 --startup-gap > vt-low-reorder.diag 2>&1
```

Compare the decoder in-flight peak, output batch when input resumes, and matched decoder turnaround. If the restricted SPS reduces the retained frames while steady inputs and throughput remain comparable, the Windows result supports the reorder-buffer hypothesis. If both behave the same, run the documented codec-property A/B with the original fixture. Keep the default settings for the first live retest.

### Decoder low-latency experiment

Use the 720p combined test to compare the inbox Microsoft decoder with its documented codec property explicitly requested. Keep the fixture and detailed timing setting the same.

```bat
windows-probe.exe --bench combined 1280 720 60 15 bench\720p60.h264 > normal-720.diag 2>&1
windows-probe.exe --bench combined 1280 720 60 15 bench\720p60.h264 --codec-low-latency > low-latency-720.diag 2>&1
```

Check the reported codec property before and after, windowed decode-to-output delay and in-flight peak. If the hardware path ignores the request or the value was already enabled, record that. This experiment leaves production settings unchanged by default. [Microsoft H.264 low-latency property](https://learn.microsoft.com/en-us/windows/win32/medfound/codecapi-avlowlatencymode)

### Live A/B

Compare one setting per repeat. To test the Mac capture cadence hypothesis, quit the Mac development app after the default run. From the project root, launch the same signed bundle with `open -n -a "$PWD/target/dev/Local Display Dev.app" --env LOCAL_DISPLAY_CAPTURE_INTERVAL=90`. Repeat the same 60 Hz Extend workload. This changes only ScreenCaptureKit's requested minimum interval to 90% of a frame period. The Mac log shows complete and idle capture callbacks, PTS gaps, and capture-to-QUIC-write age. For the default, quit and launch normally. Keep the encoder, resolution, network and Windows settings fixed.

To test Windows diagnostic cost in a live run, quit Local Display on Windows. Open Command Prompt in the extracted folder, run `set LOCAL_DISPLAY_WINDOWS_BASIC_TIMING=1`, then run `start "" display-desktop.exe`. Compare with a normal launch from a terminal without that variable. Keep per-frame tracing off for both. Record the before and after at the same resolution and the same phase. Use the receiver's measured DXGI-accepted FPS and queue metrics. Use an external camera for physical cursor or scan-out latency.

For a separate live decoder comparison, keep detailed timing fixed and launch Windows from Command Prompt with `set LOCAL_DISPLAY_WINDOWS_CODEC_LOW_LATENCY=1` before `start "" display-desktop.exe`. Aggregate decoder logs record how often a single poll returns multiple frames and how often that happens directly on a keyframe input call. A burst recorded on a later poll may still follow a keyframe. The per-frame trace can help correlate those cases. Clear the variable or launch from a fresh terminal to return to the default.

## Windows prerequisites

Use Windows 11 x64, a normal desktop login, and the GPU vendor driver. Windows 11 N needs the optional Microsoft Media Feature Pack and a restart. Receiving uses Windows system libraries including Media Foundation, Direct3D, and ICU. The app can use a registered hardware H.264 transform or the Windows decoder with D3D11 DXVA. The capability probe counts registered hardware transforms. If a receive session reports a decoder error, save the error and probe output. [Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n) · [Windows ICU](https://learn.microsoft.com/en-us/windows/win32/intl/international-components-for-unicode--icu-) · [D3D11 video decoding](https://learn.microsoft.com/en-us/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation)

From the repository root in PowerShell, enter the native build output folder and run these checks. If using the earlier cross-built ZIP, run the same executables from its extracted folder.

```powershell
Set-Location .\target\x86_64-pc-windows-msvc\debug
.\windows-probe.exe
.\display-desktop.exe --smoke-test
```

The first probes D3D11 and registered codecs and also checks capture capabilities for future host work. The receiver itself does not request screen capture access. The second checks that the GPUI window and native fonts initialize, then exits.

## Pair the two computers

Connect both computers to the same Wi-Fi network. Open Local Display and choose **Add Device** on each computer. On one computer, choose **Pair** beside the other. On the other computer, choose **Continue** on the incoming request. Compare the eight digits directly on both screens and choose **Codes match** on each only if all digits match. Return to **Displays**. Paired computers appear there automatically once authenticated. Existing pairs can skip this step.

## Start an extended session

1. On the Mac, choose **Extend my desktop…** for the paired Windows computer. Select 1280×720 at 60 Hz. Review the native macOS Local Network or Screen Recording prompt if one appears.
2. On Windows, accept the incoming request naming the Mac. To skip future prompts on this computer, turn on automatic acceptance in Local Display Settings. Only a trusted peer can request that Windows receive its display.
3. In Mac Display Settings, confirm that **Local Display** is separate from the physical display. Move TextEdit onto it and check static text, scrolling, window motion, and local video on Windows.
4. Open **Stats** on either computer. The Mac shows Windows DXGI-accepted presents once a receiver sample arrives. Check both endpoint readings during motion. DXGI acceptance and GPUI scene submission both precede physical panel output.
5. Use **Alt+Enter** in the Windows video window for fullscreen and **Esc** for windowed mode. Close the video window or choose **Disconnect** on either computer. Verify the temporary Mac display disappears. Repeat at 1920×1080 and 2560×1440, starting each run at 60 Hz.
6. Run for ten minutes at each passing mode. Include cursor movement, window dragging, text scrolling, browsing and video. Try one interruption and record what happens before retrying. From **Settings → Diagnostics**, export the latest session report from either endpoint. On Windows use **Open Log Folder** to collect any requested detailed local log.

Normal discovery uses IPv4 DNS-SD and exact mutual certificate authentication on the local network. If discovery is unavailable, the Windows manual connection under **Settings → Diagnostics** can use the Mac's Wi-Fi address and port 45820 with an existing paired identity. A separate terminal workflow is available for diagnosis.

## Terminal diagnostics

To reproduce the developer certificate exchange, export a public certificate on each computer. On the Mac, run from the repository:

```sh
LD_APP="$PWD/target/dev/Local Display Dev.app"
"$LD_APP/Contents/MacOS/display-desktop" --pair export "$PWD/target/dev/mac-device.der"
```

On Windows, from the folder containing `display-desktop.exe`, run the export command.

```powershell
.\display-desktop.exe --pair export .\windows-device.der
```

Copy only the two DER files to the opposite computers over a transfer method you control. Keep each displayed SHA-256 fingerprint visible. If needed, show it again with `--pair fingerprint`.

On the Mac, import the Windows certificate using the full fingerprint from the Windows screen:

```sh
"$LD_APP/Contents/MacOS/display-desktop" --pair trust windows "$PWD/target/dev/windows-device.der"
```

On Windows, import the Mac certificate using the full fingerprint from the Mac screen:

```powershell
.\display-desktop.exe --pair trust mac .\mac-device.der
```

The label is local. macOS Keychain and Windows DPAPI protect private identity material. The DER files and displayed fingerprints contain public data. Repeating the import with different certificate data under an existing label requires explicitly removing that pin. Use `--pair list` or `--pair forget LABEL` to inspect or revoke trust.

### Direct-IP diagnostic session

On the Mac, find the Wi-Fi IPv4 address in System Settings → Wi-Fi → Details → TCP/IP. Substitute it for the example below. Launch the signed host through Launch Services so macOS attributes Screen Recording to the app:

```sh
LD_HOST=MAC_LAN_IP
open -n -a "$LD_APP" --stderr "$PWD/target/dev/mac-wireless-host.log" \
  --args --host "$LD_HOST:45820" windows extend
tail -f "$PWD/target/dev/mac-wireless-host.log"
```

Wait for **host is ready for its paired receiver**. If macOS requests Local Network access, review the normal prompt for Local Display. Manual IP avoids dependence on multicast discovery.

On Windows, run the GUI with local logs:

```powershell
.\display-desktop.exe 2> .\windows-wireless-receiver.log
```

Open **Settings → Diagnostics**, then open **Manual connection**. Paste the Mac's address and port under **Host address**. Select the trusted label **mac**, leave 1280×720 at 60 Hz, and choose **Extend**. The command-line equivalent is:

```powershell
.\display-desktop.exe --receive MAC_LAN_IP:45820 mac extend 1280 720 60 2> .\windows-wireless-receiver.log
```

Start the Mac host with `mirror` and select **Mirror** in the receiver for the separate mirror check.

To stop the Mac host after the session, identify the exact `display-desktop --host` process and send it a normal termination signal. A disconnected receiver can reconnect to the same running host. Verify display removal on both normal close and link interruption before trying sleep/wake.

## Measurements

Stats use bounded periodic samples on the authenticated QUIC control stream. Host readings include capture and encoder cadence, encode latency, queue depths, drops and transmitted cadence. Receiver readings specify DXGI-accepted presents on Windows or GPUI scene submissions on macOS, with decode and render timing where available. The Windows local log adds the selected adapter and decoder, decoder queue and MFT timing, DXGI return codes, and DXGI frame statistics on supported swap chains. Neither presentation API reading measures physical scan-out. The change between smoothed RTT samples is not packet jitter. Stats report whole-process CPU and resident memory when sampled. GPU utilization and motion-to-photon latency require separate measurement.

The Windows log is at `%LOCALAPPDATA%\Local Display\data\logs\local-display.log`. For a short, controlled frame trace in PowerShell, quit Local Display, set `$env:RUST_LOG = 'info,display_desktop::session=trace,display_platform_windows::receiver=trace'`, and relaunch from that terminal. On macOS use the same filter through `RUST_LOG=info,display_desktop::session=trace` when launching the bundle executable. Compare captures by frame identifier. Compare stage time differences only within each computer. Detailed tracing can affect performance. Use interval logging for baseline runs and reserve per-frame tracing for diagnosis.

On Windows, use Task Manager to observe the app's CPU, working set and GPU engine. During video playback record the **Video Decode** and **Video Processing** engine readings where available. On macOS, record process CPU and RSS and use Metal System Trace when measuring the renderer. Report each endpoint separately. Available path throughput needs a separate, controlled LAN capacity test. Streaming payload bitrate alone measures application demand. For end-to-end display latency, use a shared visual clock or external high-speed recording. The host and receiver monotonic clocks have independent origins.

After the baseline, leave the session running for ten minutes and repeat at 1080p. Try a brief Wi-Fi disconnect on one endpoint, restore it, and note whether the session reconnects and each virtual display is removed. Record whether multicast and manual IP behave differently. The media path uses bounded reliable QUIC with a per-write deadline and keyframe recovery after sender queue pressure. Adaptive bitrate and a two-device impairment run remain open.

## Next performance investigation

Use the first physical session as the comparison point. That run established pairing and extended display operation. The user reported visible drops and inconsistent responsiveness, and the receiver averaged 32.0 DXGI submissions/s at 1080p/60 and 20.3 at 1440p/60 during playback. Treat the longer 1440p decoder turnaround and the decoded-frame replacements as leads to investigate. [Physical test results](test-results.md#physical-mac-to-windows-wi-fi)

1. **Reproduce on the same two peers.** Start with the pinned native Windows build and the signed Mac developer bundle. Record both build IDs, GPU and driver, physical monitor refresh, receiver window or fullscreen state, and the active Wi-Fi route. Use the same foreground, unobscured receiver and a deterministic 60 FPS motion pattern with visible frame numbers. Run 15 seconds idle, 30 seconds of controlled scrolling and dragging, then 60 seconds of full motion at 720p/60, 1080p/60 and 1440p/60. Repeat each run three times. Retain both endpoint logs for each run and use the same workload and settings for comparisons.
2. **Account for frames before they reach Windows.** Correlate capture, encoder input and output, send enqueue and completion, and receiver arrival using a frame identifier. Use each endpoint's monotonic clock for its own stage timings. Record capture and encoded cadence, drops at each queue, in-flight work, QUIC write waits or deadlines, sender-side loss, keyframe recovery, and receiver arrival gaps and bursts. Log timings, counters, sizes and frame metadata. Keep screen content and private identity data out of the traces.
3. **Isolate the Windows decoder with local replay.** Use a generated H.264 stream with the live stream's negotiated dimensions, cadence, profile and keyframe structure. Run the same native receiver with paced 60 FPS and idle-to-burst input. Compare replay with the physical run. In `crates/platform-windows/src/receiver/decoder.rs`, separate access-unit conversion and copy time, wait in the pending queue, `ProcessInput` and `ProcessOutput` call time, and input acceptance to returned output. Record pending and submitted high-water marks, need-input and stream-change results, frames returned per poll, unmatched sample timestamps, and the selected MFT and DXVA path. Report median, p95 and p99 stage times and separate first-frame and idle recovery from steady motion.
4. **Trace frame pacing and backpressure through presentation.** In `crates/app-desktop/src/session/receive/windows.rs` and `crates/platform-windows/src/receiver.rs`, correlate packet arrival, decoder polling, each available surface, and successful or replaced presents. In `crates/platform-windows/src/receiver/renderer.rs`, count `DXGI_ERROR_WAS_STILL_DRAWING`, `DXGI_STATUS_OCCLUDED`, retries and successful submits separately. Compare frame intervals and missed refreshes against the 16.7 ms frame period using presentation traces or a high-speed recording of the frame-numbered pattern. Measure input-to-photons with an external recording that sees both the input event and responding Windows display. Record CPU, working set and GPU engine activity on Windows and process CPU and memory on the Mac. Compare runs with and without tracing to check its overhead.
5. **Verify topology at each mode change.** On macOS, record the display IDs and online and active membership before Extend, after activation and after Stop session. On an activation timeout, save the app timestamps and compare them with an independent public Quartz query and available WindowServer events before retrying. Compare failed starts with successful starts and keep activation failures separate from the frame timing analysis. After repeated stops, check that only the original displays remain and the Windows receiver makes no further submissions.
6. **Use the traces to choose the first fix.** Compare stage and queue distributions across modes and local replay versus Wi-Fi. Locate the first sustained frame-rate deficit, explain the largest measured queues or waits, and account for decoded frames replaced before present. Change one demonstrated bottleneck at a time. Repeat the baseline workload and then a ten-minute full-motion run at each higher mode. Require smooth visible cadence near 60 FPS during controlled full motion, consistent response after idle and while scrolling, bounded resource use, and clean teardown before expanding scope. Record both the traces and the user's assessment.
