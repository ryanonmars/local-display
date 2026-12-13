# Status

## Stable everyday-use baseline

Use the notarized macOS 0.1.0 (3) release at `/Applications/Local Display.app` and **Local Display 0.1.0 (5)** in the internal **Personal Testing** group on iPhone and iPad. Build 5 is the retained mobile baseline. Keep `target/dev/Local Display Dev.app` for isolated development. [macOS downloads](https://github.com/ryanonmars/local-display/releases/tag/v0.1.0) · [Mobile setup](IOS.md#internal-testflight)

Physical Apple receiver checks covered secure pairing, trusted reconnection, Extend, Mirror, hardware decoding, and cleanup. Verified IP-capable wired and Wi-Fi runs used the same authenticated transport. Earlier results include native iPad geometry and independent cursor checks. Mac-to-Mac evidence is from native same-Mac testing. [Compatibility](COMPATIBILITY.md)

During everyday use, connect from the regular Mac app. Use Arrangement when you need to move the extension or check its logical scaling. After stopping a session, macOS Displays should return to the usual screens. Reopen the mobile receiver when returning from its home screen. Sleep, wake, relaunch, and reconnect timing are useful observations during the pause. Manual update checks are available on the Mac when the display session is idle.

Windows receiver requalification is the next development phase. [Windows handoff](WINDOWS.md)

## Earlier qualification

## Native iPhone and iPad receiver

The SwiftUI app uses the desktop Rust receiver, Bonjour, Keychain, VideoToolbox, and MetalKit. A signed build on a physical iPhone 16 Pro discovered and paired with the Mac, accepted a one-sided invitation, and displayed an AppKit window on an independent macOS virtual display. Physical mirroring, hardware decode, returned receiver statistics, and virtual-display cleanup were verified. The signed simulator received all three initial extended modes and exercised rotation, automatic acceptance, and background cleanup. [Mobile build and use](IOS.md) · [Mobile test evidence](testing/test-results.md#native-apple-mobile-receiver)

Physical iPad verification and an isolated no-internet network test remain open. The Windows receiver performance investigation remains open for the next session with the personal Windows computer.

Apple validated and processed the signed 0.1.0 (1) archive. App Store Connect shows the build as **Testing**, with the account holder as the sole tester in the Personal Testing internal group. The separate Local Display app record uses `com.ryanpoelker.localdisplay.mobile`. [Distribution workflow](IOS.md#internal-testflight)

## Preview.3 connection and diagnostics

Start an extended or mirrored session from the Mac. The paired receiver asks for consent by default and can opt into automatic acceptance. The Windows app exposes receiver operation. Stats are available on both endpoints and separate host, receiver and QUIC measurements. Diagnostics exports the latest session report locally and opens the log folder. Refer to the [portable Windows test procedure](testing/windows-receiver.md) for graduated physical testing.

The Windows decoder now bounds outstanding work, avoids an access-unit copy and skips repeat blits when a DXGI present is busy. Timings now separate Media Foundation queuing and calls from render submission. The previous 333 ms captures combined decoder turnaround. The source of the delay within those stages, the work laptop’s frame rate and physical cursor latency need a new two-computer trace. Adaptive bitrate, one-way latency, GPU utilization and path capacity measurement remain open.

## Desktop redesign

Displays shows authenticated trusted devices that are available for the relevant role. My Devices manages online and offline trust, local nicknames and revocation. Add Device opens an expiring pairing listener only for its workflow. Settings saves the appearance, name and display defaults. The signed Mac app retains the existing host permission path. Design preview runs with in-memory fixtures. [UI and preview guide](UI.md) · [Discovery lifecycle](ARCHITECTURE.md#device-availability-and-trusted-devices)

The compatibility matrix and test log distinguish redesigned UI checks from the previous physical streaming results. Physical Windows retesting of the redesign awaits Windows access. The earlier performance findings still guide the next two-computer investigation. [Compatibility](COMPATIBILITY.md) · [Tests](testing/test-results.md)

Displays and My Devices now share the grouped Settings surfaces. Pairing and connection setup open as sheets. Session status sits on the device row, with optional receiver statistics. Design Preview includes 28 states with replay and a reduced-motion comparison. [Motion and preview controls](UI.md#design-preview) · [macOS verification](testing/test-results.md#desktop-motion-and-connection-states)

Displays and pairing now use larger computer illustrations. macOS has a read-only arrangement sheet, and Design Preview adds seven draggable or mirrored layouts. The signed app and native 720p/60 regressions confirmed read-only geometry and display removal. [Arrangement](UI.md#display-arrangement) · [Release motion measurements](testing/test-results.md#illustrated-displays-and-arrangement)

## First physical Mac-to-Windows session

Automatic Wi-Fi discovery and eight-digit interactive pairing worked on the Apple Silicon Mac and Windows 11 PC. The 720p/60 extended desktop was visually confirmed and ran for ten minutes without disconnecting. Windows reported hardware decode and Direct3D presentation at 1080p/60 and 1440p/60 as well. The user described the experience as noticeably glitchy, with visible frame drops and inconsistent responsiveness. [Physical test results](testing/test-results.md#physical-mac-to-windows-wi-fi)

During playback, the Windows receiver averaged 32.7, 32.0, and 20.3 presentations/s at 720p, 1080p, and 1440p respectively. Average decoder turnaround was 138.3, 115.5, and 332.6 ms. The turnaround includes waiting for output. The source of that wait and the gap between decoded and presented frames remain unresolved. The next two-computer performance pass starts with stage-by-stage tracing and controlled replay when physical Windows hardware is available. [Investigation procedure](testing/windows-receiver.md#next-performance-investigation)

At shutdown the user stopped the session and confirmed that macOS Displays listed only the usual screens. The Windows video receiver exited, the control window closed normally, and the Windows Local Display processes and their sockets were gone. [Shutdown check](testing/test-results.md#shutdown-check)

The locked MSVC build, Windows capability probe, GPUI smoke, and 960-frame Media Foundation DXVA and Direct3D 11 synthetic run passed during bring-up. The Mac Keychain and Windows DPAPI backends passed native tests on their respective systems. [Native Windows bring-up](testing/test-results.md#native-windows-bring-up)

## macOS baseline and display activation

The second development slice wires a macOS ScreenCaptureKit capture worker, required hardware VideoToolbox H.264 codec, authenticated QUIC media stream and GPUI Metal receiver. The developer commands start extend or mirror, disconnect, and reconnect with bounded retry and native display/codec teardown. Each new mode is negotiated on a new lease. The signed developer bundle at `target/dev/Local Display.app` now opens the native Screen Recording onboarding from Extend or Mirror. On macOS 27.0 arm64 the app visibly displayed the explanation and Allow button. Consent and relaunch succeeded through the built-in setup. The grant survived a rebuild with the same signing identity. The local receiver visibly showed a real AppKit window and an ordinary TextEdit document moved to the virtual display, including scrolled text, window movement and video. The host and receiver used mutual TLS over IPv4 loopback.

- CoreGraphics independently confirmed a separate display and native AppKit window placement on it. See [native test results](testing/test-results.md) for tested sizes, refresh rates, and teardown paths.
- Live testing covered ten minutes at 720p/60, 160 seconds each at 1080p/60, 1440p/60 and 4K/60, and 80 seconds at 4K/30. Native mirror, fullscreen, host stop, receiver close and forced process termination were also exercised. The 4K/60 video workload averaged 31 receiver scene submissions per second. VideoToolbox encode turnaround was the largest measured stage at that setting. Measurements used a debug build with both endpoints on one Mac.
- The original receiver close released virtual displays and left AppKit views with Metal layers alive. The native close observer now detaches the AppKit view after window close. The repeated-session regression restored the receiver drawable count to baseline.
- Host/receiver transport and control tests cover rejected peers, malformed or oversized messages, an independent media stream, a failed connection followed by a retry, and host rejection. A hardware test exercised the new AVCC encode/decode bridge. These are partial pipeline evidence.

The roadmap is wireless-first. Ethernet and other IP-capable interfaces share the QUIC transport. Dedicated direct USB-C is optional.

See [real macOS desktop test](testing/macos-desktop-session.md), [test results](testing/test-results.md), and [compatibility](COMPATIBILITY.md).

The macOS teardown check rendered real desktop frames in 25 consecutive 720p sessions. The backing drawable count returned to baseline after the last close. The pinned GPUI stopped-display-link retention remains separate. [Windows handoff](testing/windows-receiver.md)

A 1080p retest before the Windows bring-up hit intermittent CoreGraphics activation timeouts. WindowServer recorded the displays while the creating process missed them in its activation check. The Mac subsequently rebooted and the cause remains unknown. Post-restart work tightened display enumeration checks. The later physical Windows sessions negotiated 1080p/60 and 1440p/60. Reliable repeated activation at those modes remains open. The 25-cycle teardown evidence covers 720p. [Mac restart and activation evidence](testing/test-results.md#mac-restart-during-follow-up-mode-checks)
