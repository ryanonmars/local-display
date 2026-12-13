# Compatibility

## Retained baseline

| Configuration | Evidence |
| --- | --- |
| Apple Silicon macOS 0.1.0 (3) host | Signed and notarized public release. Apple hardware evidence covers hosting with Extend, Mirror, display placement, independent cursor, HiDPI scaling, and lease cleanup. |
| macOS receiver | Native same-Mac loopback exercised real captured desktop content, Extend, Mirror, and cleanup. Separate-Mac receiver performance remains unqualified. |
| iPhone and iPad 0.1.0 (5) | Physical Apple mobile pairing, trusted reconnection and reception verified. Wi-Fi and IP-capable wired playback were exercised on tested routes. Retain the internal TestFlight build for everyday use. |
| Windows 11 x64 receiver | Earlier native and physical receiver verification. The current build still needs native and physical retesting. |

Earlier tests include 720p, 1080p, and 1440p at 60 Hz and native iPad Extend at 2732 × 2048 encoded pixels with 1366 × 1024 logical points. Actual cadence varies with source activity, device, and network. Mobile receiving requires the app to stay in the foreground. Wireless coexistence, discovery delay, and recovery after sleep or sustained interruption remain limitations to check during everyday use. [Mobile guide](IOS.md) · [Windows handoff](WINDOWS.md)

## Engineering evidence by development pass

Each claim below lists its evidence. Compilation verifies a target artifact. Native runtime verification requires running on the operating system. Physical verification requires the relevant GPU, displays, machines and cables.

| Work item | macOS arm64 | macOS Intel | Windows x64 |
| --- | --- | --- | --- |
| GPUI desktop baseline | Signed control app, native streaming receiver, graphical pairing and remote-host controls verified on Apple Silicon before the redesign. | Previous compilation checked. Intel runtime pending. | Previous native MSVC build, window and font smoke test, graphical pairing and receiver verified on Windows 11. |
| Redesigned desktop and authenticated presence | Signed app and production screens inspected on Apple Silicon. Preview inspected in light and dark at standard and compact sizes. Background discovery, authentication, expiry, and revocation passed automated tests. | Redesigned UI runtime pending. | Windows x64 LLVM/MinGW cross-link passed. Native MSVC build, redesigned UI and physical discovery and streaming retest pending. |
| Grouped device views, modal pairing and connection motion | Signed arm64 app checked. All 28 preview states inspected in light and dark at compact size, with selected standard-size checks. Live preview motion, cancellation and reduced motion checked. | GUI runtime pending. | Windows x64 LLVM/MinGW cross-link passed. Physical GUI and motion verification pending. |
| Illustrated displays and dedicated arrangement | Signed app renders the artwork and shows read-only Quartz geometry, including the built-in display without a session. The native Displays shortcut worked. Three real 720p/60 loopback sessions verified an independent rectangle during capture and its removal on close. Preview dragging, keyboard placement, and reduced motion were checked at default and compact size. | Compilation and runtime pending for this pass. | Windows x64 LLVM/MinGW cross-link passed. Interactive arrangement is available in Design Preview. Production geometry and native GUI verification are pending. |
| Protocol, direct-IP QUIC, DNS-SD | Automated loopback tests passed, including bounded video framing and DNS-SD advertisement. Physical Wi-Fi discovery and pinned streaming verified with Windows. | Shared implementation. Runtime untested. | Discovery and pinned QUIC loopback tests passed. Physical Wi-Fi discovery and pinned streaming verified with macOS. |
| Interactive pairing and identity | Native Keychain and diagnostic pin checks passed. The two-device code comparison and approval worked with Windows. | Implementation shared. Runtime untested. | Native DPAPI and loopback pairing tests passed. The two-device code comparison and approval worked with macOS. |
| Independent virtual displays | Physical 720p, 1080p, 1440p, and 4K backing at 30/60 verified with fresh leases. 4K has a 1920×1080 logical desktop at 2×. Sixteen cycles restored the original display set. AppKit placement, normal release, and SIGKILL cleanup passed. Intermittent 1080p activation timeouts remain unresolved. | Probe compilation verified. Runtime untested. | IddCx architecture and signing researched. Host driver integration deferred. |
| H.264 hardware codec and renderer | Native VideoToolbox hardware encode and decode verified with real captured desktop content. Metal presentation observed with a receiver trace. | Native codec runtime untested. | Media Foundation DXVA and Direct3D 11 verified on RTX 3060 Laptop GPU with synthetic 720p/60 video and real Mac desktop streams. Windows reported per-process Video Decode engine activity. |
| Host screen consent | Bundled host explanation and Allow button visually verified. Automated tests for gating, denial history, revocation and relaunch state. Native consent and relaunch verified. The grant survived rebuilding under the same signing identity. | Implementation shared. Runtime untested. | Native capture consent researched. Runtime untested. |
| True extended desktop end to end | Native same-Mac loopback at 720p/60, 1080p/60, 1440p/60, 4K/30 and 4K/60. TextEdit was moved and scrolled, and window movement and video were verified. Moving video achieved about 31 scene submissions/s at 4K/60. | Unverified. | Physical Wi-Fi reception from macOS visually verified at 720p/60. Windows reported live decoding and presentation at 1080p/60 and 1440p/60. Windows hosting requires a virtual display driver. |
| One-sided initiation and shared stats | Authenticated invitation, cancellation, revocation, consent defaults, and bidirectional stats verified in local tests. Native two-peer GUI acceptance pending. | Runtime untested. | Optimized x64 cross-build. Physical auto-accept, actual decoder/presentation pacing and cross-device stats pending for preview.3. |
| Wireless frame pacing and responsiveness | The Mac hosted the physical test. Capture cadence and sender backpressure still need a controlled two-peer trace. | Unverified. | Sampled DXGI presentation averaged 32.7, 32.0, and 20.3 FPS at 720p/60, 1080p/60, and 1440p/60. The user reported visible drops and inconsistent responsiveness. Sustained smooth 60 FPS and input-to-photons latency remain unverified. |
| Mirror | Native same-Mac smoke passed with physical display capture, hardware codec and receiver paint counters. No display was added. | Unverified. | Physical Mac-to-Windows mirror and Windows host capture pending. |
| Session lifecycle | Authenticated control and reconnect tests passed. Native receiver close, host stop and forced process termination removed the virtual displays. A Windows peer reconnected on mode changes. macOS Displays returned to the usual set after the physical shutdown. Network loss and sleep remain unverified. | Unverified. | Native close-and-reopen test and loopback keyframe and graceful stop test passed. A continuous ten-minute physical run and Wi-Fi reconnects on mode changes passed. Receiver exit and process and socket cleanup were checked at shutdown. Recovery after network interruption and sleep remains unverified. |
| Receiver resource cleanup | 25 real 720p closes in one process restored native window, view, layer and Metal drawable counts. Display leases all released. Separate GPUI display-link retention remains. | Unverified. | Native window close and reopen passed. Repeated streaming resource cleanup measurements pending. |

Wireless testing comes first. The same transport can use IP-capable Ethernet and other wired networks, with physical tests still pending. Dedicated USB-C is optional. The other host and receiver combinations require separate physical validation. [Windows receiver test plan](testing/windows-receiver.md) · [Mac-to-Windows results](testing/test-results.md#physical-mac-to-windows-wi-fi)

## Apple mobile receiver

Deployment target is iOS and iPadOS 17. The physical verification used an iPhone 16 Pro on iOS 27.2.1. The Mac must run a version that recognizes the mobile platform identifiers in authenticated presence.

| Work item | Apple Silicon simulator | Physical iPhone | Physical iPad |
| --- | --- | --- | --- |
| Universal app and shared Rust engine | ARM64 Debug and Release compiled. Native navigation and rotation were tested. | Signed ARM64 install and launch verified. | Universal target compiled. Device unavailable. |
| Bonjour, pairing, and trust | Signed live discovery, eight-digit approval, and authentication verified with a Mac host. | Local network consent, automatic discovery, eight-digit pairing, and reconnect after Mac relaunch verified. | Device verification pending. |
| Extended desktop | Live 720p, 1080p, and 1440p sessions at 60 Hz. Visible AppKit window on the virtual display at 720p. | Real 720p/60 AppKit window visually verified. Live 1080p/60 and 1440p/60 sessions measured. | Device verification pending. |
| Mirror, hardware video and telemetry | Live mirroring and native Metal rendering verified. Hardware decoder unreported in Simulator. | Live mirror visually verified. VideoToolbox reported hardware decoding and both endpoints exchanged measured statistics. | Hardware and thermal verification pending. |
| Cleanup and lifecycle | Host stop, simulator background stop, manual and automatic acceptance, and virtual display removal tested. | Receiver and host disconnects released their sessions. | Background, lock, and repeated cleanup verification pending. |
| Offline and display modes | Standard 16:9 modes supported. Network with no internet and native aspect-ratio negotiation pending. | No-internet LAN, sustained load, thermal, and motion-to-photon tests pending. | Same work pending on iPad hardware. |

[Mobile test evidence](testing/test-results.md#native-apple-mobile-receiver) · [Build and distribution](IOS.md)
