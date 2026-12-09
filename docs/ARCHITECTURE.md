# Architecture

## Workspace

| Crate | Responsibility |
| --- | --- |
| `display-desktop` | GPUI interface, authenticated presence, pairing and session orchestration. The macOS host owns permission onboarding. Ports, trust checks and media I/O stay outside the view components. |
| `display-core` | UI-independent application configuration. The separate desktop session module currently coordinates the native macOS components. |
| `display-protocol` | Versioned, length-prefixed control messages, mode bounds, capability flags, and compatibility tests. |
| `display-discovery` | DNS-SD advertising, browsing, and validation. Routes preserve IPv6 link-local interface scope. |
| `display-transport` | QUIC/TLS 1.3 with exact peer pins. Pairing, presence, and media use separate ALPN identifiers. |
| `display-pairing` | Confirmed peer pins, display metadata, diagnostic fingerprint exchange, and credential storage on both desktop platforms. |
| `display-platform-macos` | Native display management, ScreenCaptureKit, and VideoToolbox. Objective-C isolates private selectors and native media objects. |
| `display-platform-windows` | Media Foundation and Direct3D 11 receiver, plus a hardware and Windows Graphics Capture probe. |

Add a Windows driver when the native probe confirms the needed capture and device paths. Introduce shared traits around proven lifecycles. Device discovery, authentication, and transport can be reused by future receivers alongside a platform decoder and renderer.

## Apple mobile receiver

`display-receiver` contains the desktop receive loop and is shared by the desktop GPUI and iOS applications. It handles requests, bounded wire frames, keyframe startup, periodic statistics, reconnection, and graceful stop. The codec and presentation sink own platform resources. The H.264 AVCC parser resides in `display-protocol` and is shared by the Apple receiver adapters.

`display-ios` connects the shared transport, pairing and receiver crates to SwiftUI through a small C ABI. Xcode links a static XCFramework for ARM64 iOS and ARM64 Simulator. The high-rate callback borrows validated encoded slices on a Rust worker. Control callbacks carry small JSON events. The Swift view owns the on-demand Metal surface and presents the newest VideoToolbox output. The app uses the platform Bonjour stack and builds without GPUI or the macOS platform crate. [Apple mobile architecture and build](IOS.md)

## Device availability and trusted devices

At launch, a background IPv4 DNS-SD browser watches `_ldpresence._udp.local.` for compatible route hints. The installation advertises presence when it has at least one trusted identity. The presence worker verifies exact saved certificates over a bounded, mutually authenticated QUIC exchange. Only an authenticated reply can supply an available device's platform and capabilities. The Displays list intersects those replies with the local trust store and the capabilities needed by this installation. My Devices lists the whole local trust store. [Trust and revocation](SECURITY.md#device-identity-and-trust)

Discovery coalesces identical route changes. The worker rechecks authenticated peers while mDNS hints survive, gives explicit removals a short grace period, and retires stale leases after missed checks. Browse failures retry in the background with bounded backoff. The UI receives snapshots when the device list changes. Add Device opens its own `_ldpair._tcp.local.` browser and temporary pairing listener for up to three minutes. Finishing pairing or closing its dialog stops the listener and withdraws the advertisement.

The desktop shell owns navigation, settings and connection dialogs. Its live services and design-preview fixtures have separate entry paths. Shared GPUI components render both paths, and the preview uses only in-memory state. [Design system and preview](UI.md)

## End-to-end session boundary

The control flow starts with a discovered or manually entered IP address. After first-time pairing, the endpoints authenticate before a session negotiates mode and codec. A host owns the exclusive session and its virtual-display lease. Configure the lease, wait for the negotiated OS mode, then capture the corresponding display ID. On interruption use a bounded reconnect grace period. Remove the lease on terminal failure or expiration. Recreate it after suspend or process restart only with a fresh authenticated negotiation. Windows needs a driver-side stale-owner policy because the driver can outlive its controlling application.

The data path sends platform-native frame handles to the hardware encoder. The transport owns encoded chunks only. The receiver runs the hardware decoder and gives a platform-native surface to its renderer. Maintain bounded capture, encode, network, decode and present queues. Drop expired work at each boundary. Configuration changes carry a stream generation, flush obsolete frames, and start with codec parameters and a keyframe.

| Boundary | Expected ownership |
| --- | --- |
| Virtual display | Host-only lease with stable display ID, negotiated mode, explicit release and fallback cleanup. |
| Capture and encode | macOS ScreenCaptureKit CVPixelBuffer and VideoToolbox. Windows WGC or DXGI with D3D11 textures and Media Foundation. |
| Decoder and rendering | macOS VideoToolbox and Metal. Windows Media Foundation and native Direct3D swap chain. A separate native receiver window keeps presentation pacing independent of GPUI. |
| Diagnostics | Stage-local timestamps and counters plus queue depth and GPU/codec state. True end-to-end latency requires a camera or calibrated event measurement. |

Start with 8-bit H.264 4:2:0 for hardware support. Compare color range/matrix, bitrate, keyframe recovery, and small-text quality on a real desktop before introducing another codec or chroma format. Capture at physical pixel resolution while publishing logical size and scale for HiDPI once negotiated end to end.

## Decision records

- [Platform and control plane choices](architecture/0001-native-architecture.md)
- [Platform compatibility](COMPATIBILITY.md)
- [Native and automated test results](testing/test-results.md)

## Display initiation

The Mac binds its media listener and sends an invitation over the authenticated presence endpoint for the chosen device. The receiver checks current trust, local capabilities, outstanding invitations and active sessions. It asks for consent by default, or accepts trusted requests if the receiver preference is enabled. Consent expires after 25 seconds and a cancelled invitation withdraws the prompt. The accepted receiver dials the host over mutually authenticated QUIC using the invitation's authenticated source address. The Mac enforces the configured mode when it receives the media request. Receiving requires no capture permission and cannot start hosting.

## Current macOS session

Only host actions can request Screen Recording. CoreGraphics preflight reports usable access. The app tracks whether it has previously requested or seen access and stores the selected host mode in its own preferences. On return from System Settings the app checks access again. A newly observed grant requires relaunch before capture starts. Receiver entry points have no dependency on Screen Recording.

The display owner, ScreenCaptureKit callback, and hardware encoder live behind the Mac adapter. ScreenCaptureKit uses the negotiated display ID, and mirror uses the primary display. The host user authorizes one paired identity and one mode per host invocation. A new extended session creates one virtual display lease. If native activation times out, the adapter may try once more after confirming the previous display went offline. The worker stops its capture before its encoder and lease are released. An unexpected disconnect, CLI shutdown or receiver close also unwinds the worker.

One bidirectional QUIC stream carries start, acceptance, keyframe requests and stop. Peers that negotiate the statistics ALPN exchange a bounded host or receiver sample every five seconds over that stream. Legacy peers keep the original media ALPN. The UI retains the latest sample from each endpoint and a local export retains the last report across disconnect. A host frame identifier correlates trace events across endpoints. Stage durations come from local clocks. A separate reliable unidirectional stream carries bounded H.264 AVCC access units (SPS/PPS accompany each IDR). This first path prioritizes verification and frame dependencies. Loss and congestion comparisons with QUIC DATAGRAM remain open. The host native and Rust queues are bounded, and the host drops dependent frames after overflow until the next IDR. The receiver keeps only the newest decoded frame for GPUI. Hardware receives the decoder's retained CVPixelBuffer and aspect-fits the surface. This path does not use an image widget or software conversion.

A display reconnect opens a new mutually authenticated connection, negotiates a new session, and receives a fresh H.264 keyframe.

## Windows receive path and native resource ownership

One shared receive state machine handles authenticated connect, exact mode negotiation, bounded video reads, a first keyframe, cancellation and reconnect. macOS publishes only the latest decoded IOSurface-backed pixel buffer to the GPUI window. After AppKit closes that window, the macOS adapter detaches the weak receiver view on the main queue to release its Metal backing layer. Windows owns its Media Foundation transform, D3D11 device, bounded compressed input queue, latest decoded GPU surface, DXGI swap chain and native receiver HWND on the same worker thread. The Windows adapter can open an asynchronous hardware transform or the synchronous Windows H.264 transform with DXVA and decoder-bound D3D11 surfaces. The GPUI window handles discovery, pairing, and session controls. The Windows worker times pending input, codec calls, output readiness, video processor and DXGI calls separately. It caps decoder submissions and retains the newest completed decode for presentation. A busy swap-chain retry reuses a previously drawn buffer if a newer frame has not replaced it.

On a local Stop, the receiver drops its decode/render sink and requests cleanup. The host stops capture before sending its acknowledgement and retains the media stream until the acknowledgement. The diagnostic direct-listener advertisement uses `_ldisplay._udp.local.`. Both endpoints enforce the same exact mutual TLS identity checks over discovered and manual routes. Windows receiving runs independently of the IddCx driver.
