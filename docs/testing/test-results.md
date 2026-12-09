# Test results

## Mac sender cadence on a physical iPhone

The 1440p TestFlight build 1 report matched a Mac sample with 27.05 complete ScreenCaptureKit frames/s, a 36.89 ms mean gap between complete source timestamps, 2.54 ms mean display-to-callback time, 27.25 encoder output FPS, and 26.31 ms mean submit-to-encode-callback time. The capture and encoder drop counters were zero in that sample. Ordinary ScreenCaptureKit idle callbacks occurred alongside complete frames. The user workload during the matching interval was not recorded. The phone decoded at the received rate in its corresponding sample.

Quartz verified independent virtual displays running at 60 Hz in every controlled Mac-to-iPhone mode. The Mac used a ScreenCaptureKit queue of three, included the system cursor, and sent only complete desktop frames. Static phases delivered nearly zero complete frames after warm-up. Under moving content, the full-speed 60 FPS movie repeatedly exceeded 55 completed QUIC writes per second. Earlier 720p/1080p Mac loopback results appear below. The test uses an actual AppKit window with four 12-second phases and trims the first and last two seconds of each phase. Display delivery, per-frame encoder latency, and QUIC writes are separate measurements. [ScreenCaptureKit frame status](https://developer.apple.com/documentation/screencapturekit/scframestatus) · [Minimum frame interval](https://developer.apple.com/documentation/screencapturekit/scstreamconfiguration/minimumframeinterval)

| Mac host mode | Scroll write FPS, 100% / 90% interval | Window movement write FPS, 100% / 90% | Movie write FPS, 100% / 90% |
| --- | ---: | ---: | ---: |
| 720p/60 | 52.75 / 44.00 | 52.50 / 51.38 | 56.05 / 59.02 |
| 1080p/60 | 48.38 / 55.50 | 54.00 / 58.12 | 56.79 / 59.37 |
| 1440p/60 | 40.38 / 39.88 | 44.75 / 40.12 | 56.79 / 59.07 |

The 90% minimum-interval trial produced mixed results, so 100% remains the default. At 1440p, all 136 writes of access units larger than the receiver's 512 KiB stream receive window took more than 10 ms in the initial scroll and movement captures. They were keyframes. A filled sender queue caused dependency drops and requested new keyframes. Stream credit is a candidate contributor. This test did not isolate it from congestion-window behavior, receiver scheduling, or rate control.

In the same signed Mac build, a two-slot sender queue absorbed more of these bursts. The 1440p/60 extended mode now uses two slots by default. Other modes keep one. Override with `LOCAL_DISPLAY_SEND_QUEUE=1` or `2` for a controlled comparison. Both paths keep the existing reference-frame and keyframe recovery rules. Counts below come from complete report windows inside each workload phase.

| 1440p/60 workload | QUIC write FPS, 1 / 2 slots | Write gap p95 / p99, 1 → 2 slots | Capture callback to completed write p95, 1 → 2 slots | Native queue drops / sender drops, 1 → 2 slots |
| --- | ---: | ---: | ---: | ---: |
| Scroll | 45.75 / 51.36 | 69.38 / 90.78 → 42.61 / 71.90 ms | 72.39 → 44.43 ms | 16 / 15 → 0 / 0 |
| Window movement | 41.62 / 56.75 | 79.40 / 91.96 → 22.59 / 67.32 ms | 86.55 → 41.71 ms | 88 / 69 → 1 / 1 |
| Movie | 56.90 / 56.59 | 21.58 / 24.43 → 23.36 / 32.95 ms | 25.40 → 28.85 ms | 0 / 0 → 0 / 0 |

The isolated, unpaced VideoToolbox benchmark produced 209.7, 139.1, and 79.6 hardware output FPS at 720p, 1080p, and 1440p with three frames in flight. At 1440p, one in flight produced 52.6 FPS and three in flight averaged 37.54 ms submit-to-callback. Each case completed all 240 synthetic NV12 frames after warm-up. These results isolate throughput from per-frame latency and use the same hardware requirement, real-time configuration, and disabled frame reordering as production.

The signed Mac build also ran the same 1440p workload over authenticated loopback with two slots selected by default. It averaged 57.3, 56.7, and 55.9 completed writes per second across scroll, movement, and video. The movie phase had 17.12 / 24.05 / 48.27 ms median / p95 / p99 gaps between complete receiver reads, with 55.0 Metal scene submissions per second in the logged receiver sample. The window displayed the AppKit workload and closing it released the virtual display. Build and validation jobs were active during this loopback pass. Motion-to-photon, cursor-only pacing, sustained Wi-Fi performance, and Windows runtime behavior still require testing.

Use `tests/performance/macos/encoder-throughput.m` to isolate hardware throughput and `tests/performance/macos/sender-trace.py` to join sender and receiver traces by frame ID. Pacing is measured separately on each endpoint. Receiver frame-read p50, p95, p99 and maximum are recorded locally in build 2. The measurement includes receiver application scheduling and does not measure panel presentation.

The follow-up on TestFlight build 2 reused the existing iPhone trust relationship and the signed Mac's two-slot default. At 1440p/60, scroll, window movement, and video measured 44.75, 45.13, and 56.89 writes/s. Window movement had a 45.48 ms p95 write gap, below the one-slot control's 79.40 ms and above the first two-slot run's 22.59 ms. During window movement the Mac captured 43.26–48.96 FPS in its complete report windows and the iPhone decoded every frame reported received. During video an iPhone sample reported 57.0 decoded FPS and 55.2 Metal submissions per second; that interval includes the end of playback. The user also moved the real cursor after playback. Exact movement start and stop timestamps were not captured, so this exercise does not establish cursor-only FPS or latency. The iPhone reported hardware decoding and Quartz verified display removal after host disconnect.

A separate repeat ended during playback so a TestFlight build 2 export could preserve a moving sample. The export reported 276 receiver read gaps with median 14.72 ms, p95 29.93 ms, p99 133.50 ms, and maximum 150.28 ms. The phone received and decoded 55.21 FPS at a mean decode time of 3.75 ms. It submitted 45.21 FPS to Metal and counted 50 drops in the receiver video pipeline. The host capture and encode sample was 54.86 FPS. The two endpoints reported no path packet loss in their respective samples. Read gaps still include application scheduling, and the aggregate receiver drop counter does not isolate mailbox replacement from unsuccessful GPU submission. After playback stops, idle samples can replace the last moving sample in the diagnostics export.

## Native Apple mobile receiver

The M3 Pro Mac hosted a physical iPhone 16 Pro on iOS 27.2.1 using the shared pinned-QUIC receiver. The user granted local network access, compared and confirmed the eight-digit code, and manually accepted an invitation initiated by the Mac. Quartz confirmed an independent 720p desktop. The user saw the AppKit test window moved from the built-in display onto it. The phone reappeared after the Mac app relaunched and accepted another session without a new pairing. The user also saw the Mac's main desktop during a physical 720p mirror session. The phone reported hardware H.264 decoding in every physical mode. After receiver-side and host-side disconnects, the Mac released the three tested display leases and reported its original display set.

Each physical extended session used the same AppKit workload with 15 seconds each of static text, automated scroll, window movement, and 60 FPS movie playback. The table shows the last logged approximately five-second sample for each endpoint during playback. Host and receiver report intervals differ slightly. Receiver bitrate and RTT come from the iPhone. Metal submissions count work submitted to the GPU. Panel scan-out, input-to-photons, mobile GPU/CPU utilization, and thermal performance were not measured.

| Requested mode | Mac capture / encode / sent FPS | iPhone decoded / Metal submissions FPS | Mean iPhone decode | Received bitrate | iPhone QUIC RTT | iPhone RSS | iPhone drops in sample |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 720p/60 | 57.0 / 57.0 / 56.8 | 56.8 / 56.8 | 2.11 ms | 11.37 Mbps | 11.62 ms | 115.0 MiB | 0 |
| 1080p/60 | 51.8 / 52.0 / 52.4 | 51.4 / 51.0 | 2.85 ms | 24.79 Mbps | 11.82 ms | 121.1 MiB | 2 |
| 1440p/60 | 54.7 / 54.7 / 56.0 | 54.8 / 53.2 | 3.83 ms | 42.86 Mbps | 10.71 ms | 121.0 MiB | 8 |

In a 1440p window-movement interval the Mac averaged 29.4 completed sends/s, while the iPhone decoded and submitted 31.0 FPS with 5.53 ms mean decode and zero receiver drops in that interval. The Mac averaged 64.4 ms from capture callback to completed QUIC write, with a 103.4 ms interval maximum and 150 cumulative host send drops at the corresponding report. The 1440p workload ended with 200 cumulative host send drops in the last host performance sample. Mac CPU during the selected video samples was 15.2%, 25.7%, and 39.5% of one core respectively. Several physical workloads exceeded 30 complete capture FPS. This run confirms a sender-side loss of cadence at 1440p during window movement. The current measurements do not isolate network capacity, sender buffering, and encoder timing, and the earlier Windows decoder delay remains unresolved.

The Apple Silicon simulator separately tested production Bonjour, eight-digit pairing, live extended streaming at 720p, 1080p, and 1440p, mirroring, rotation during streaming, trusted automatic acceptance, and background teardown. A short 720p mirror sample measured 56.6 decoded FPS and 55.8 Metal submissions FPS. The simulator did not report hardware acceleration. At 720p a real AppKit window was moved onto the independent virtual desktop and seen in the simulated display.

Formatting, strict workspace Clippy, the locked macOS workspace build, 86 Rust tests, and Windows x64 LLVM/MinGW cross-compilation checking passed. All ten Xcode tests passed on both the iPhone 16 Pro and the 12.9-inch fifth-generation iPad Pro simulators. Eight Rust native tests are opt-in. Native Mac probes separately verified VideoToolbox hardware encode/decode with Metal and AppKit window placement. The Rust XCFramework built in Debug and Release for device ARM64 and simulator ARM64. The device Release binary's signature and universal device-family declaration were checked. Inspection found VideoToolbox and Metal dependencies with no AppKit, ScreenCaptureKit or macOS virtual-display imports. The build still emits transitive Cargo future-compatibility notices for `block` and `proc-macro-error2`. Physical iPad, isolated offline LAN, sustained mobile load, responsiveness and thermal measurements remain open.

## Preview.3 physical regression and preview.4 capture tests

The local Mac log contained the three most recent physical sessions on the Dell Precision 3590 through the Beryl AX router. They ran for roughly 100 seconds at 720p, 175 seconds at 1080p, and 210 seconds at 1440p. The virtual mode requested 60 Hz in every session. The DXGI rates below come from the tester. The supplied Windows log has separate, matched receive and presentation measurements. [Windows stage analysis](windows-streaming-comparison.md#physical-preview3-evidence)

Capture medians use five-second windows with at least 20 complete capture frames per second to exclude startup and largely static intervals. Network medians use five-second windows over 2 Mbps. The capture and network reporting intervals start at slightly different times. Queue depths are snapshots and drops are cumulative.

| Mode | Capture windows | Complete capture / encoder input / output FPS | Median encode time | Encoder outstanding peak in snapshots | Native queue / send drops at last host sample | Network windows | Median written FPS | Median / largest interval-mean QUIC write | Tester DXGI FPS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 720p/60 | 18 of 19 | 29.74 / 29.74 / 29.83 | 8.35 ms | 1 | 0 / 0 | 19 of 20 | 29.80 | 0.051 / 0.058 ms | 25.6 |
| 1080p/60 | 32 of 34 | 29.56 / 29.56 / 29.47 | 15.53 ms | 1 | 9 / 17 | 33 of 34 | 29.60 | 0.052 / 2.682 ms | 26–27 |
| 1440p/60 | 36 of 41 | 29.65 / 29.65 / 29.65 | 25.69 ms | 2 | 447 / 461 | 37 of 42 | 27.83 | 3.212 / 104.482 ms | ~20 |

Median host process CPU was 15.2%, 22.6% and 31.3% of one logical core, respectively. Median RSS was 112.5, 109.8 and 108.5 MiB. At 720p, encoder throughput tracked complete capture and the transport accepted the same cadence without sender drops. At 1440p, one window averaged just 6.4 writes/s at 26.3 Mbps and 104 ms per completed write. The nearby capture interval measured 37.7 complete frames/s and the QUIC RTT was 13.6 ms. A second window averaged 16.2 writes/s and 47 ms per write. The measured upstream cadence was around 30 FPS, with additional sender stalls at 1440p. The later Windows log adds decoder wait and DXGI retries. GPU execution and physical frame age remain unmeasured. A completed write records acceptance by QUIC and can precede delivery.

The host now logs idle and other ScreenCaptureKit samples, gaps between presentation timestamps on consecutive complete source buffers, callback-to-QUIC-write age, and sampled receiver statistics when the peer supplies them. Apple's idle status records that macOS skipped creating a new frame because the display did not change. [Apple ScreenCaptureKit frame status](https://developer.apple.com/documentation/screencapturekit/scframestatus)

The signed Mac build was tested with an AppKit window on the actual virtual 60 Hz display. A 60 FPS movie, scrolling and window movement were held constant while alternating the 100% capture interval with a 90% interval. The movie results below use one full five-second window per run. Quartz verified each of the five independent displays and their removal after the corresponding runs.

| Mac loopback mode | Complete capture FPS at 100% / 90% | Mean gap between complete movie timestamps at 100% / 90% | Mean capture callback to completed write at 100% / 90% |
| --- | ---: | ---: | ---: |
| 720p/60 | 56.9 / 58.6 | 17.42 / 17.12 ms | 7.73 / 7.82 ms |
| 1080p/60 | 55.0 / 58.2 | 18.17 / 17.18 ms | 14.48 / 13.94 ms |

Moving the AppKit window at 90% yielded 53.7 and 51.6 complete FPS, versus 55.7 and 55.3 at the respective resolutions with 100%. Playback at half speed on the same 720p/60 mode and 100% interval produced 28.9 complete FPS, a mean 33.79 ms gap between complete timestamps, and 14.3 idle callbacks/s while QUIC writes averaged 44 µs. Cadence depended on the workload in these tests and the full-speed movie produced well above 30 FPS at both tested intervals. The 90% interval stays opt-in for the physical comparison. Measure display-to-callback timing and transmitted FPS along with complete cadence. Test the Windows endpoint separately before attributing the regression to ScreenCaptureKit.

### Preview.4 verification

Formatting, locked builds, strict Clippy, workspace tests, six opt-in macOS tests and three signed receiver lifecycle cycles passed. The 14 Mbps authenticated network-only loopback delivered all 900 frames at 60.0 FPS with 18.2 ms p95 frame gaps and estimated 3.22 ms p95 upper enqueue-to-read age. Clock calibration uncertainty was 0.15 ms. This run measured one Mac using loopback rather than wireless.

FFmpeg decoded all 240 pictures from the original and reorder-restricted synthetic VideoToolbox clips with identical checksums. Independent NAL validation found only the four SPS payloads differed. The Windows offline probe parser accepted all fixtures on the Mac. Both optimized Windows executables cross-linked as AMD64. The desktop executable remains Windows GUI and the stage probe uses a console. Physical execution is pending on the same Dell. [Repeatable tests](windows-receiver.md)

## Preview.3 connection and pipeline diagnostics

The locked macOS workspace build, strict Clippy, workspace tests and six opt-in native tests passed. The native tests covered hardware VideoToolbox and Metal, positioning an AppKit window on a virtual display, display recreation across available modes, and cleanup after SIGKILL. The final signed bundle passed three repeated 720p lifecycle cycles and restored the baseline display topology every time. In those cycles, 96 frame IDs matched across capture and encode, QUIC write, and receiver handling. A short idle sample of the production window showed 1.2–1.8% CPU and 56 MB of process memory in macOS top. The Windows x64 release cross-built with the locked dependencies and the documented GPUI shader build patch. Cross-target strict Clippy passed. The PE has the AMD64 machine type, Windows GUI subsystem, and an embedded GPUI manifest. The executable imports the Windows UCRT, Media Foundation, Direct3D, DXGI, DirectWrite, the system D3D compiler and ICU. This pass had no physical Windows runtime.

The same Apple M3 Pro Mac hosted and received a real AppKit window over authenticated loopback at three modes. The window was placed on the independent virtual display. Static text, scrolling, motion and video ran for 20 seconds each at 720p and 1080p, and 24 seconds each at 1440p. Quartz verified each independent display and its disappearance after the process stopped. During video playback, complete five-second report windows produced these means. The last-column latency describes the one-process capture-to-scene sample at each report, before physical presentation.

| Build and mode | Capture FPS | Encode FPS | Decode FPS | Scene FPS | Video Mbps | Encode ms | Decode ms | Capture-to-scene ms p50 / p95 / max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Preview.2, 1440p/60 | 56.8 | 56.8 | 56.8 | 55.8 | 38.7 | 22.6 | 2.6 | One sample, 29.7 |
| Preview.3, 720p/60 | 56.8 | 56.8 | 56.8 | 56.8 | 6.3 | 7.2 | 1.8 | 15.1 / 18.7 / 18.7 |
| Preview.3, 1080p/60 | 55.7 | 55.7 | 55.7 | 54.9 | 25.0 | 13.9 | 2.2 | 22.9 / 25.1 / 25.1 |
| Preview.3, 1440p/60 | 55.2 | 55.2 | 55.2 | 54.2 | 44.7 | 24.3 | 3.4 | 38.5 / 40.9 / 40.9 |

The new playback samples logged 0, 10 and 19 scene drops respectively. Mean process CPU was 30.6%, 37.7% and 53.6% of one core. Mean RSS was 89.7, 108.2 and 117.7 MiB. The shorter 1440p preview.2 playback run reported 35.8% CPU and 116.1 MiB RSS. It supplied one full five-second frame window. These separate runs at different observed bitrates do not isolate an instrumentation cost. The 1440p preview.3 receiver measured 3.3 ms mean loopback RTT during playback. No GPU utilization or full display latency was measured.

The historical Windows decoder turnaround (~333 ms at 1440p) covered enqueue to collected output, including H.264 preparation, pending input, Media Foundation calls and wait for decoder output. An asynchronous transform signals readiness. The synchronous fallback can block on the receiver worker that also reads media and services D3D. ScreenCaptureKit draws the cursor into the captured video, so cursor delay shares every media stage. The workload needed to locate the current Windows delay has to run on that GPU. [Microsoft asynchronous MFT contract](https://learn.microsoft.com/en-us/windows/win32/medfound/asynchronous-mfts) · [Microsoft basic MFT processing model](https://learn.microsoft.com/en-us/windows/win32/medfound/basic-mft-processing-model) · [Apple ScreenCaptureKit](https://developer.apple.com/videos/play/wwdc2022/10155/)

Changes avoid a full H.264 framing copy, avoid redundant busy-present blits, suspend synchronous output checks after MF_E_TRANSFORM_NEED_MORE_INPUT until new input, and bound outstanding decoder work to 64 submissions with a fresh authenticated session and keyframe on recovery. The cap is an overload safeguard rather than a latency target. The sender retains its bounded frame queue and dependent-frame recovery. Per-frame tracing correlates IDs across endpoints while elapsed time stays local to the operating system that recorded it. Private data and desktop content stay out of exported reports. Physical Windows before-and-after comparisons, animation cost during a real two-computer connection, path capacity, adaptive bitrate and full motion-to-photon measurements remain open. [Windows Wi-Fi retest](windows-receiver.md)

Entries record the state of the project at the time of each test. See the [compatibility matrix](../COMPATIBILITY.md) for current verification status.

First development session, 2026-12-06 local time. Apple M3 Pro, macOS 27.0 (26A428), Xcode 27.2 (27B52), Rust 1.100.1. Run commands from the repository root.

| Check | Evidence |
| --- | --- |
| `cargo fmt --all -- --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed on macOS. Cargo reports future-compatibility notices from GPUI's transitive `block 0.1.6` and `proc-macro-error2 2.0.1`. |
| `cargo build --workspace --locked` | Passed on macOS arm64. |
| `cargo test --workspace --locked` | 12 automated tests passed. Four native tests are opt-in and passed separately. Two configuration tests, one DNS-SD test with independent loopback advertiser and browser sockets, six protocol tests, and three QUIC tests. |
| `cargo test --locked -p display-platform-macos --test native -- --ignored --test-threads=1` | All four passed on physical Apple Silicon hardware. Verified topology and release, SIGKILL cleanup, VideoToolbox and Metal readback, and retention of the decoded buffer after native teardown. |
| `cargo run --locked -p display-desktop -- --video-preview --smoke-test` | Exited successfully with `native_window=true` and `preview_painted=true`. A hardware-decoded NV12 CVPixelBuffer was submitted via GPUI's native Metal surface API. |
| `cargo check --locked --target x86_64-apple-darwin -p display-desktop` | Passed for the desktop and its native probe dependency. Intel compilation only. |
| `cargo check --locked --target x86_64-pc-windows-msvc -p display-core -p display-protocol -p display-discovery` | Passed from macOS. GPUI app MSVC cross-check separately failed in Ring because the Windows C runtime headers were absent. |
| `cargo build --workspace --all-targets --locked --target x86_64-pc-windows-gnullvm` | Passed with LLVM/MinGW 20261202. Linked desktop PE executable. Windows runtime and Windows hardware untested. |

## Native evidence

The macOS virtual-display probe registered an independent, online and active display at 1280×720/60 Hz. The display had a separate desktop origin and was outside the mirror set. It was removed on release. A second process independently observed the live display then killed its own child probe with SIGKILL and verified display removal. A temporary 1080p mode-switch experiment left the display online after release until the owner exited. The retained probe uses one mode.

VideoToolbox confirmed hardware encode and decode of four distinct synthetic 1280×720 NV12 frames using 60 Hz timestamps. The emitted bitstream contained 1,049 bytes for this pattern. Decoded luma was checked, every decoded frame was IOSurface-backed, and Metal readback verified a converted frame. Both Metal input planes referenced the original decoded IOSurface. This test does not exercise sustained throughput or real screen capture.

The capture permission preflight returned false. The project has not captured a real screen or run an end-to-end display session. No second desktop, wired peer, Windows driver or physical interop test was available.

## First transport measurement

`cargo run --locked -p display-transport --example control-rtt` measured a single run of 500 request/reply round trips after 50 warmup requests in a debug build. Results were p50 0.170 ms, p95 0.239 ms and p99 0.265 ms over IPv4 loopback and established encrypted QUIC. These are application control RTTs. Actual capture-to-display latency, wired and wireless performance, queue behavior under congestion, and sustained CPU/GPU/memory have no measurements yet.

Five one-second-spaced `ps` samples of the idle debug GPUI process, beginning about two seconds after startup, showed 0.8–1.0% CPU and 99,552–99,728 KiB RSS. The window was open without scanning or video. No GPU utilization was sampled.

## Second development session

| Check | Evidence |
| --- | --- |
| Workspace format, strict Clippy, build, and tests | Passed on macOS. 26 automated tests passed. |
| Opt-in native macOS platform suite | Six tests passed on M3 Pro. Verified all eight resolution/refresh combinations across 16 independent create/remove cycles, reported mode from a separate process, independent placement, ordinary native window movement, normal and SIGKILL cleanup, and native H.264/Metal hardware. |
| Opt-in Keychain test | One native test passed. It used a temporary isolated item, verified non-overwriting storage and ownership across reads, and then removed the item. |
| Production H.264 bridge | A separate hardware harness opened the VideoToolbox encoder for all eight resolution/refresh combinations. At 720p its generated keyframe plus three dependent AVCC access units decoded through the production decoder. These frames were synthetic. |
| GPUI native video sample | Smoke test exercised GPUI native paint with a hardware-decoded sample. |
| Windows probes | MSVC-target Cargo check and strict Clippy passed for the Windows probe. The workspace linked with LLVM/MinGW. Windows runtime and a native MSVC workspace link remain unverified. |
| Actual extended desktop capture | Bundled app preflight reported Screen Recording unavailable. End-to-end capture, captured-window visibility, sustained performance, and live lifecycle verification remain open. |

The current implementation logs live capture, encode, decode, and scene-submission rates, bit rate, stage timings, queue/drop counters, and network RTT once a real stream runs. No sustained desktop metrics were collected in this session. Decoder-to-scene and loopback capture-to-scene exclude display presentation and scan-out.

The current GPUI release pulls in `block 0.1.6` through the legacy Objective-C family, and `proc-macro-error2 2.0.1` through `stacksafe-macro 0.1.4`. GPUI's current `0.1` stacksafe constraint cannot resolve to upstream `1.x` via a lockfile refresh. Keep the validated patch-level Rust and fixed GPUI release for this slice and evaluate replacement APIs in a separate GPUI migration. [Rust static type warning](https://github.com/rust-lang/rust/issues/74840) · [Rust proc-macro warning](https://github.com/rust-lang/rust/issues/127909) · [RustSec unmaintained advisory](https://rustsec.org/advisories/RUSTSEC-2026-0173)

## Screen Recording onboarding

The signed `local.localdisplay.development` bundle on macOS 27.0 arm64 visibly showed the page text, **Extend**, and **Mirror** after GPUI's macOS font backend was enabled. Clicking **Extend** displayed the explanation and **Allow Screen Recording** control. A regression check compares native system-font glyph widths in the GPUI smoke test. Automated tests cover the first host intent, the one native request, missing or revoked permission, and retaining the selected mode through relaunch.

Workspace formatting, strict Clippy, build, and locked tests passed. The workspace reported 29 passed and 7 opted out. The separate native H.264 round-trip and offscreen Metal test passed on Apple M3 Pro using four synthetic 720p frames. The Windows probe passed a locked MSVC-target cross-check and strict Clippy. Native Windows capture and driver installation have no runtime evidence yet.

The bundled passive preflight reported that Screen Recording was unavailable. Native grant, relaunch after the grant, actual desktop capture and performance measurements await approval in macOS.

## Real macOS extended desktop

The user approved Screen Recording through the native onboarding. The signed bundle reported access after relaunch and after a rebuild with the same signing identity. The app started a 720p/60 extended session through its normal GUI. A separate AppKit process moved its window from physical display 1 to virtual display 100. The correct blue panel and label were visible in the receiver. A later run moved a TextEdit window via the application's **Move to Local Display** command and showed the expected scrolled line numbers in the receiver. Receiver fullscreen and return to windowed mode also worked.

On a physical Apple M3 Pro with macOS 27.0 build 26A428, the app hosted and received through the same process over IPv4 loopback. It used ScreenCaptureKit, required hardware VideoToolbox for both AVC directions, pinned mutual TLS over QUIC, and GPUI's native Metal surface. Static and animated content came from a real desktop window. A local motion-pattern clip played in the window through AVFoundation during the video phase. The tests used a signed debug bundle and a 960×540-point receiver viewport on the Retina panel.

The activation guard produced one false negative before the retry change. WindowServer had accepted and enabled the requested display, and recorded removal after the app released it. An independent launch then succeeded. The adapter now logs online-list membership and active state separately and allows one fresh attempt after confirmed cleanup. Display changes still use a fresh lease per negotiated mode.

A 20.9 s Metal System Trace attached to the 720p receiver during scrolling. Local Display had 1,007 matched drawable command buffers. App-attributed active GPU work had a median of 0.342 ms and a 95th percentile of 0.705 ms per matched command buffer. The trace recorded 1,006 drawable presentation callbacks over 20.48 s, or 49.1 per second. Callbacks can include repeat frames. Hardware GPU utilization, VideoToolbox engine utilization, and on-glass latency remain unmeasured.

### Video playback measurements

Each run used four equal phases. The duration includes static text, scrolling, movement and playback. The table uses complete five-second report windows in the video phase. FPS, bitrate, per-stage encoder/decoder times and CPU are means. The capture-to-scene time, RTT and RSS are medians. The process CPU and RSS cover both endpoints on one Mac.

| Mode | Workload duration | Capture / encode / decode / scene FPS | Payload Mbps | Capture delivery / encode / decode ms | Capture-to-scene ms | RTT ms | CPU % | RSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 720p/60 | 10:00 | 56.8 / 56.8 / 56.8 / 56.3 | 8.3 | 0.2 / 7.4 / 2.3 | 19.1 | 3.4 | 39.3 | 45.9 |
| 1080p/60 | 2:40 | 55.9 / 55.9 / 55.9 / 55.1 | 25.2 | 0.1 / 13.7 / 2.2 | 22.4 | 2.5 | 37.0 | 105.0 |
| 1440p/60 | 2:40 | 56.5 / 56.5 / 56.5 / 55.6 | 45.3 | 0.2 / 23.2 / 2.7 | 37.7 | 3.1 | 31.8 | 117.5 |
| 4K/60 | 2:40 | 31.1 / 31.1 / 31.1 / 30.7 | 48.9 | 0.6 / 92.7 / 4.9 | 106.2 | 5.5 | 30.2 | 119.1 |
| 4K/30 | 1:20 | 28.4 / 28.4 / 28.3 / 28.3 | 36.8 | 0.6 / 48.6 / 4.5 | 65.2 | 4.9 | 30.3 | 116.7 |

Capture-to-scene starts at the ScreenCaptureKit callback and ends at GPUI scene submission. Latency samples use the last rendered frame in each included report window and exclude compositor time and scan-out. RTT measures QUIC round-trip time separately. RSS excludes kernel and other process allocations. No wireless throughput, photodiode, or end-to-end input latency measurement was performed.

Drop counts in complete windows are listed as capture / encoder / native encoded queue / send queue / GPUI coalescing. Counts exclude startup and intervals that cross phase boundaries. The native encoded queue commonly sampled at depth zero and the one-slot send queue reached depth one. Those are report-time depth samples.

| Mode | Static | Scroll | Window movement | Video |
| --- | --- | --- | --- | --- |
| 720p/60 | 0/0/0/0/53 | 0/0/0/0/259 | 0/0/24/0/195 | 0/0/0/0/71 |
| 1080p/60 | 0/0/0/0/1 | 0/0/0/0/65 | 0/0/0/0/65 | 0/0/0/0/30 |
| 1440p/60 | 0/0/0/0/2 | 0/0/18/21/70 | 0/0/23/27/102 | 0/0/0/0/31 |
| 4K/60 | 0/0/0/0/1 | 2/0/10/6/52 | 0/0/3/2/31 | 1/0/0/0/13 |
| 4K/30 | 0/0/0/0/0 | 0/0/0/0/15 | 0/0/0/0/10 | 0/0/0/0/0 |

At 4K/60 the encoder callback averaged about 93 ms during video and actual receiver scene submission averaged 30.7 fps. At 4K/30 the shorter run lowered encode time to 48.6 ms while averaging 28.3 scene submissions per second. An isolated low-latency VideoToolbox session configured and prepared successfully but did not pass the app’s hardware-acceleration verification. A separate maximum-frame-delay experiment returned VideoToolbox’s property unsupported error. The shipped path keeps hardware verification and the original encoding settings. [Low-latency VideoToolbox](https://developer.apple.com/documentation/videotoolbox/kvtvideoencoderspecification_enablelowlatencyratecontrol) · [Frame-delay property](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_maxframedelaycount)

### Repeated receiver closes

The signed GUI stayed open for four consecutive 720p sessions. After the receiver closed each time, the virtual display disappeared. The idle GUI went from 100.3 MiB RSS before the first session to 128.9 MiB after the third and approximately 130 MiB after the fourth. `vmmap` found ten surviving 1920×1080 Metal drawables after four closes. Their mapped sizes totaled approximately 81 MiB. `heap` reported five GPUI native views and five Metal layers with only the main window visible. Decoded NV12 mappings had zero residency in that sample.

A temporary control repeatedly opened and closed four empty GPUI windows with the same viewport. It retained only the main view, main layer, and main-window drawables. Routing live close requests through GPUI’s programmatic removal in a separate build still left streaming drawables and layers after close, so the application retains its original close path. These short runs identify retained resources. They do not establish the owning reference or multi-hour memory behavior.

The 1080p and 1440p video phases exceeded their configured long-term encoder bitrate targets. Before wireless performance can be claimed, evaluate explicit rate limits alongside quality, GOP recovery and queue pressure. [Average bitrate semantics](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_averagebitrate) · [Data-rate limits](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_dataratelimits)

The full 720p, 1080p, 1440p and 4K/30 captures released their leases on window close. A forced exit of the 4K/60 app also restored the original physical display set. The tests establish repeatable cleanup on this Mac. Multi-hour memory stability and two-device reconnect remain open.

## Metal receiver lifecycle regression

In the prior signed GUI, allocation backtraces and a weak-reference A/B probe identified the closed GPUI AppKit view as the owner carrying the Metal backing layer. The native window was already gone. An AppKit notification block from `-[NSView _commonAwake]` held a strong reference to the view. The graph also showed dispatch/display-link and QuartzCore pointers. Those edges were not all established as owning. With the same real 720p receiver, a public AppKit `removeFromSuperview` after close cleared both weak references. Production now observes `NSWindowWillCloseNotification` and detaches the original GPUI receiver view on the main queue after AppKit closes. No private ivars, forced texture releasing, close substitution, or change to video data was needed. [NSWindow close](https://developer.apple.com/documentation/appkit/nswindow/close%28%29?language=objc) · [NSView removal](https://developer.apple.com/documentation/appkit/nsview/removefromsuperview%28%29?language=objc)

`tests/performance/macos/receiver-lifecycle.sh target/dev/metal/NEW_RUN` launched the signed app on the M3 Pro with its normal consent. Twenty-five independent 720p/60 extended sessions in PID 86694 each painted actual desktop frames, then used the native close action. All 25 captures and virtual display leases completed cleanup. The process released each session's decoder and QUIC state and retained its idle window. Quartz showed the original two physical displays afterward. The report uses process RSS and separately measured physical footprint.

| Sample | RSS MiB | Physical footprint MiB | Resident IOSurface MiB | Receiver Metal drawables |
| --- | ---: | ---: | ---: | ---: |
| Before first connection | 96.4 | 148.3 | 10.0 | 0 |
| During first connection | 111.7 | 189.1 | 34.3 | 3 |
| After close 13 | 106.2 | 182.4 | 10.0 | 0 |
| After close 25 | 107.8 | 159.2 | 10.0 | 0 |

Native GPUI views, native windows, and Metal layers each returned to one. The heap also showed pin-specific GPUI CVDisplayLink allocation count increasing from one to 83. The pinned dependency intentionally skips releasing stopped display links to avoid a CoreVideo thread crash. Direct allocations for this class grew by 125,952 bytes. The teardown fix reclaims the closed views and Metal drawables. It does not reclaim those stopped CoreVideo timer objects or explain the full residual process footprint. A GPUI migration should rerun the regression and macOS compatibility checks. [Upstream CVDisplayLink workaround](https://github.com/zed-industries/zed/pull/32116)

## Windows receiver development build

The Windows-native backend passed strict MSVC-target Clippy. The full app passed strict x64 LLVM/MinGW target Clippy and linked as PE32+ x64. The Windows native close-and-reopen test compiled. Hardware decoder selection, GUI/runtime behavior, visual correctness, and interop have not yet been exercised on Windows. The test package is for the local physical laptop run. [Windows Wi-Fi handoff](windows-receiver.md)

## Isolated VideoToolbox encoder timing

A native M3 Pro probe supplied prepared IOSurface-backed 420f frames with translating tiles and fine detail. Each paced sample used two seconds of warmup and ten seconds of measurement. The probe excluded ScreenCaptureKit, QUIC, decoding and rendering. Times measure submission through the encoder output callback, including internal waiting. Hardware was confirmed. Producer-side skips at the in-flight cap are separate from VideoToolbox drops.

| Mode | In-flight limit | Paced output FPS | Mean callback turnaround |
| --- | ---: | ---: | ---: |
| 4K/60 | 3 | 30.5–36.2 | 73–89 ms |
| 4K/60 | 6 | 54.2 | 100.5 ms |
| 1440p/60 | 3 | 59.9 | 23.7 ms |
| 1440p/60 | 6 | 59.9 | 24.1 ms |
| 4K/30 | 3 | 28.8 | 55.5 ms |

The isolated result confirms that 4K encoder delay can occur with the receiver absent. It cannot quantify concurrent capture or decode overhead in the live run. Six submissions in flight improved throughput but increased turnaround. Video-range NV12 and a speed-over-quality hint showed no reliable gain. Maximum frame delay of one was rejected. Low-latency mode configured and prepared, but the hardware-status check returned unsupported. Keep the production settings while measuring capture surface availability and VideoToolbox in-flight depth separately on a real workload. The previous desktop and this microbenchmark use different inputs. [ScreenCaptureKit queue depth](https://developer.apple.com/documentation/screencapturekit/scstreamconfiguration/queuedepth) · [VideoToolbox low latency](https://developer.apple.com/documentation/videotoolbox/kvtvideoencoderspecification_enablelowlatencyratecontrol)

## Mac restart during follow-up mode checks

The signed `34550da` bundle finished the 25-cycle 720p test at 23:36 local time. Native probes also passed all eight resolution/refresh combinations. A later 1080p live regression got two activation timeouts. WindowServer logged successful settings application and subsequent removal for both display IDs. In a second attempt, a separate public Quartz reader briefly saw the attempted display IDs in the online or active list while the creating client missed them. A sampled launch also spent time blocked inside AppKit's synchronous display-system query before session startup.

The Mac rebooted at 23:43:55. The archived ColorSync display service report covering 23:37–23:39 recorded 90 seconds of CPU over 164 seconds and included WindowServer-driven profile work. The reboot report recorded one boot failure. No available panic report attributes the reboot to a particular process or display operation. Read-only profiling before the restart also found previously created Local Display ColorSync profiles. Repeated use of process-specific serial numbers can leave those profiles after the virtual monitor itself is removed. A stable, bounded identity needs separate runtime validation.

The follow-up code uses active-list membership to recognize a live, independent display. A public query of an unresolved display ID returned `UINT32_MAX` from `CGDisplayIsActive`, which a plain boolean conversion can interpret as active. That sentinel handling error is separate from the observed enumeration timeout. Post-restart validation uses read-only topology, compile checks, and ordinary automated tests. No fresh virtual display is required for those checks. [CoreGraphics reconfiguration callback](https://developer.apple.com/documentation/coregraphics/cgdisplayreconfigurationcallback)

## Native Windows bring-up

December 6, 2026 local time. Windows 11 Pro x64 build 26300, Ryzen 9 6900HS, GeForce RTX 3060 Laptop GPU driver 591.59, VS 2022 Build Tools 17.14.39, MSVC 14.44.35207, Windows SDK 10.0.26100.0, CMake 4.4.3, Rust 1.100.1 and pinned GPUI 0.2.2.

| Check | Evidence |
| --- | --- |
| `cargo build --workspace --locked --target x86_64-pc-windows-msvc` | Native build and link passed. |
| Format, strict workspace Clippy and locked workspace tests | Passed with 32 automated tests. Cargo reported a future-compatibility notice for transitive `proc-macro-error2 2.0.1`. |
| `cargo test --locked -p display-platform-windows --lib -- --ignored --test-threads=1` | Two native tests passed. The receiver initialized at 720p, 1080p and 1440p at 60 Hz. Closing a native receiver window left the next one usable. |
| `windows-probe.exe` | Hardware D3D11 feature level 11.0, BGRA8 render target, a 3440×1440 WGC monitor item and two-buffer pool, three registered hardware H.264 encoders and zero registered hardware H.264 decoders. |
| `display-desktop.exe --smoke-test` | Native window and native font checks passed. The running receiver controls were also visually checked in a window capture. GPUI logged that the optional DXGI debug interface was unavailable. |
| Synthetic 720p/60 video on the production Windows receiver | A local debug harness fed 960 paced H.264 access units. The Windows Media Foundation transform returned decoder-bound D3D11 textures. The receiver decoded 960 frames, submitted 960 DXGI presents, and recorded zero replacement drops. |

The synthetic test ran for 16 seconds of input plus startup and drain. The process used about 65 MiB working set. Windows attributed 4–15% Video Decode utilization to the process during the timed feed. Mean decoder turnaround was 0.31 ms and mean render submission time was 0.80 ms. These stage timings omit capture, network traffic, display composition, and scan-out. No Mac-to-Windows latency, throughput, or connection stability was measured.

The shared graphical pairing protocol passed Windows loopback tests before the physical run below.

## Physical Mac-to-Windows Wi-Fi

December 6, 2026 local time. An Apple Silicon Mac ran the signed developer bundle from `ee04d8c` with its existing Screen Recording grant. The Windows 11 PC above ran the native MSVC debug build of the same commit. Both apps found each other through DNS-SD. The user compared the eight-digit code and confirmed on both computers. The Mac's graphical host controls armed Extend, and the Windows graphical receiver negotiated 1280×720 at 60 Hz with the stored certificate pins. Pairing and the first session required no manually entered addresses or certificate transfers.

The receiver window initially opened behind other windows and needed to be brought to the foreground. The user saw the extended Mac desktop on Windows, moved windows onto it, saw mouse motion, and watched video. The first session ran continuously for ten minutes until an intentional close. The receiver recorded a median sampled QUIC RTT of 6.53 ms and a maximum of 7.56 ms. Its local outbound counters reported 34,005 sent packets and zero declared losses. The run did not collect the Mac sender's outbound loss counters.

The same paired Mac then accepted new receiver sessions at 1920×1080 and 2560×1440, both at 60 Hz. These used the Windows command-line receiver to select modes from the test machine. The first advertised IPv4 address timed out before the 1080p handshake. A second DNS-SD address reached through the Windows Wi-Fi interface connected with the existing pin. The receiver logged successful decode and DXGI submissions at both higher modes, with approximately 90 seconds at 1080p and at least six minutes and 25 seconds at 1440p. Both were shorter runs than the 720p baseline.

The user described the overall experience as noticeably glitchy, with visible frame drops and inconsistent responsiveness. The report did not identify a specific resolution or quantify delay. A successful session and a 60 Hz mode negotiation establish that the connection works. Playback quality at either higher mode remains unverified against a controlled workload.

The table averages complete five-second reporting intervals during live video playback. The workload was interactive and the video content was not a controlled benchmark. The last three columns are peak sampled Windows process values in each playback interval. The 720p process includes the GPUI controls. The higher-mode rows sample the separate video-only receiver process.

| Negotiated mode | Playback sample | Decoded FPS | DXGI submissions/s | Video Mbps | QUIC RTT ms | Encode ms | Decoder turnaround ms | Render submit ms | CPU % of one logical core | Working set MiB | GPU Video Decode % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 720p/60 | 75 s | 36.8 | 32.7 | 11.5 | 6.0 | 9.0 | 138.3 | 0.69 | 21.0 | 113.8 | 13 |
| 1080p/60 | 65 s | 35.0 | 32.0 | 15.9 | 5.7 | 15.6 | 115.5 | 0.88 | 22.3 | 97.9 | 26 |
| 1440p/60 | 60 s | 31.3 | 20.3 | 22.2 | 5.3 | 25.8 | 332.6 | 0.84 | 17.6 | 112.6 | 53 |

The highest five-second presentation rates within the playback samples were 50.8, 48.3 and 31.9 submissions/s, respectively. The playback samples recorded 304, 195 and 660 decoded frames replaced before their first successful Direct3D submission. The ten-minute 720p baseline recorded 415 such replacements in total. Those counters cover one drop point. The run did not track drops across capture, encode, send, decode, and composition on a per-frame basis.

Decoder turnaround starts before access-unit conversion and sample scheduling, and ends when output with a matching Media Foundation sample timestamp is collected. It includes waiting for input acceptance or output and can be large after desktop idle. The current aggregate reports no separate count for unmatched timestamps, whose turnaround is zero in the calculation. Render timing covers Direct3D work and submission. A successful DXGI submission does not establish when a frame became visible. Input-to-photons latency, host process resource use, sustained higher-mode stability, and sleep and link-interruption recovery remain unmeasured. [Next performance investigation](windows-receiver.md#next-performance-investigation)

### Shutdown check

The user stopped the session and confirmed in Mac System Settings → Displays that only the usual screens remained. The Windows video receiver process had already exited when checked. The remaining GPUI control window accepted a normal close and exited. Windows reported no remaining Local Display process or socket owned by either session process. The Mac display check confirms lease removal at the OS level. Detailed Mac capture and encoder resource counters were not collected at shutdown.

## Desktop redesign

The signed macOS arm64 bundle used the existing development signing identity. Production Displays showed an empty available list when the paired Windows PC was absent. The existing pin remained visible offline in My Devices. Add Device opened a temporary pairing view. Inspected Settings, keyboard focus and activation, and the compact layout. The separate preview rendered the light and dark palettes, trusted Windows and offline states, code comparison, pairing completion, and receiver controls and statistics. The preview process opened no Internet sockets. Its stats and device records were fixtures.

`--verify-receiver-lifecycle 3` painted real extended desktop frames at 1280×720/60 and observed three matching display lease releases after native receiver close. The signed build also passed `--smoke-test` with a native window and native font metrics. This regression did not measure GPU retention or change the previous 25-cycle findings.

Formatting, strict Clippy, the locked macOS workspace build and 52 automated tests passed. Seven native tests remain opt-in. Test coverage includes a real DNS-SD departure and return, exact mTLS presence with wrong-certificate and revocation checks, duplicate and stale route coalescing, legacy settings and trust storage, and preview launch isolation. The Windows x64 GNU/LLVM workspace cross-link passed. This redesigned build awaits native MSVC and physical Windows testing. Earlier physical Wi-Fi results continue to describe the pre-redesign build.

## Compact desktop layout

December 7, 2026. Captured and reviewed screenshots of the signed macOS bundle. The production window opened at 800 × 540 logical points and resized to 640 points wide using the native window edge. Production Settings showed all essential rows without scrolling and reported the existing Screen Recording grant. My Devices retained the offline paired identity, and Diagnostics contained the local test and manual connection.

The isolated preview was checked at 800 × 540 and 640 × 460, with its 36-point toolbar visible and hidden. Reviewed light and dark Settings, empty and populated Displays, offline device management, pairing-code comparison, and connection setup. Verified keyboard activation and focus, independent resolution and refresh selection, the 25-scenario menu, and both preview shortcuts. The preview process had no Internet sockets.

Formatting, strict Clippy, the locked workspace build, 52 automated tests, and the signed native GPUI smoke test passed. Seven native tests remain opt-in. The Windows x64 LLVM/MinGW build linked successfully. Physical Windows UI and cross-device streaming were outside this verification pass.

## Desktop motion and connection states

December 7, 2026. Reviewed screenshots of all 28 isolated GPUI preview scenarios in light and dark at 640 × 460 logical points, plus selected screens and dialogs at the default 800 × 540, with the toolbar visible. Checked the moving pairing and connection pulse on live frames, the stationary reduced-motion illustration, replay through Connecting to Connected, cancellation through Disconnecting back to Available, and the statistics disclosure. Verified Tab focus and Escape in connection setup. The signed production bundle showed the existing offline trusted device and Screen Recording grant. Escape dismissed Add Device and returned focus to the invoking button. The preview process had no Internet sockets.

On the Apple Silicon Mac, `top` one-second samples of signed debug builds put foreground preview idle CPU at 1.0–1.2% of one core before this pass and approximately 1.2–1.3% in the stable samples after it. An early display-rate pulse used roughly 60% of one core. With a 42 ms redraw interval, the active Connecting preview sampled 21.5–22.9% at steady state and sampled 0.0% after the preview lost activation. A `vmmap -summary` snapshot taken as the preview lost activation showed 68.7 MiB physical footprint. The inactive snapshot settled at 64.2 MiB. The same seven IOSurface mappings were present in both snapshots. These are short samples of the control window. Sustained leak testing, GPU utilization, and the animation cost during a physical streaming session remain unmeasured.

`--verify-receiver-lifecycle 3` in the signed bundle captured and painted real 720p/60 extended-display content over macOS loopback. Each close released the corresponding capture and display lease. Formatting, strict Clippy, the locked macOS workspace build, and 54 automated tests passed. Seven native tests are opt-in. The Windows x64 LLVM/MinGW build linked successfully. Native Windows motion, rendering, and cross-device verification remain pending for this revision.

## Illustrated displays and arrangement

December 7, 2026. Inspected the signed GPUI app on Apple Silicon at 800 × 540 and 640 × 460 logical points. Checked light and dark artwork and live pairing motion, inactive and illuminated screens, the selected-device card, grouped device rows, Reduce Motion, and the compact Settings layout. Reviewed all seven new arrangement layouts in preview. Dragged the simulated remote above the host, then docked it to the right with the keyboard. The production sheet reported the built-in main display at 3024 × 1964 backing pixels and rejected dragging. The separate worker-thread Quartz probe measured 1512 × 982 logical bounds at (0, 0).

The signed `--verify-receiver-lifecycle 3` regression read the Quartz topology during actual 720p/60 capture. Each of three cycles found an independent 1280 × 720 rectangle at (−1280, 0). Each display disappeared from the read-only snapshot after native receiver close. The regression used macOS’s existing placement. The intermittent 1080p activation issue and earlier WindowServer and AppKit enumeration observations still apply. [Prior activation evidence](#mac-restart-during-follow-up-mode-checks)

Foreground process measurements used `top` at one-second intervals on the M3 Pro, with signed previews and no streaming. CPU percentages are relative to one logical core. The previous revision was sampled only in the signed debug build with the smaller pulse.

| Build and preview state | CPU sample range | Process footprint |
| --- | ---: | ---: |
| Release, idle | 0.7–1.0% | 55 MiB |
| Release, pulsing | 5.5–9.4% | 171–172 MiB |
| Release, settled connected | 1.0–1.7% | 85 MiB |
| Debug, pulsing | 15.5–25.7% | 173 MiB |

The new pulse rests between passes. The debug median was 19.0%, down from roughly 22% in the previous short sample, with overlapping ranges. Footprint covers the whole process, including temporary GPUI allocations. Longer runs and the animation’s cost during physical streaming remain unmeasured.

Formatting, strict Clippy, locked macOS debug and release builds, and 62 automated tests passed. Eight native tests are opt-in. Strict Windows x64 LLVM/MinGW Clippy and cross-link passed. Physical Windows rendering and cross-device regression testing remain pending.

## Dedicated Arrangement page

December 7, 2026. In the signed Apple Silicon build, the arrangement sidebar page showed the Mac’s built-in main display without a receiver session. The inspector reported 3024 × 1964 backing pixels and a nominal 120 Hz. The native Displays pane opened directly and reported the corresponding 1512 × 982 logical desktop mode. Dragging the real display in the app left it in place.

In the signed Design Preview at 800 × 540 and 640 × 460 logical points, checked the active connection shortcut, selection, dragging with partial offsets, keyboard docking and nudging, canvas scaling, and normal and reduced motion. Inspected light and dark themes and the four edge, multiple-monitor, portrait, HiDPI, no-remote, streaming mirror, and mirrored host fixtures. Regression tests cover guide coordinates, cancellation, shared-edge requirements, overlap rejection, and connectivity across multiple displays. Preview mirror and multi-monitor scenarios use fixture data.

The signed `--verify-receiver-lifecycle 3` run captured and painted real 720p/60 display content in all three macOS loopback sessions. Quartz reported one independent 1280 × 720 rectangle at (−1280, 0) per session. All three display leases were released, and the probe confirmed that each display disappeared after receiver close. Physical multi-monitor and Windows runtime verification remain pending.

Formatting, strict Clippy, the locked macOS build, and 71 automated tests passed, with eight native tests opt-in. The Windows x64 LLVM/MinGW build and strict Clippy passed. Existing Cargo future-compatibility notices remain.
