# iPhone and iPad receiver

Local Display for iOS and iPadOS is a foreground receiver. An updated Mac starts an extended or mirrored desktop over the local network. The first build accepts 720p, 1080p, and 1440p at 30 or 60 Hz. The receiver preserves aspect ratio through orientation changes. macOS continues to own display arrangement, logical sizing, and capture.

## Build locally

Use Xcode, XcodeGen, and the repository’s pinned Rust toolchain on an Apple Silicon Mac. The deployment target is iOS and iPadOS 17, which provides the public VideoToolbox hardware-decoder requirements used by this app. Both Rust targets and the installed Xcode SDK are needed to generate the XCFramework. The simulator slice is ARM64.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
./scripts/build-ios-engine.sh
xcodegen generate --spec apps/ios/project.yml
open apps/ios/LocalDisplay.xcodeproj
```

Select the **LocalDisplay** scheme. To run on an iPhone or iPad, set the signing team to your existing Apple Developer team, choose the paired device, enable Developer Mode if needed, and Run. The app uses `com.ryanpoelker.localdisplay.mobile`. Generate the Rust framework again after Rust changes. For quicker Rust iterations, the script accepts `dev`. In a Debug build, launch with `--design-preview` or pass `Pairing code` as a separate launch argument to select that preview. The preview uses in-memory examples and skips network permission, connections, identity storage, and settings writes. [Apple Developer Mode guidance](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device)

Run the unit tests from Xcode or from the command line with an installed simulator name in place of the example.

```sh
xcodebuild -project apps/ios/LocalDisplay.xcodeproj -scheme LocalDisplay \
  -destination 'platform=iOS Simulator,name=iPhone 16 Pro' \
  -derivedDataPath apps/ios/build/DerivedData CODE_SIGNING_ALLOWED=NO test
```

For live simulator pairing and streaming, build with signing enabled and `DEVELOPMENT_TEAM` set to your team ID. This gives the app the identifier entitlement required by simulator Keychain. The unsigned tests use an isolated preview or test state.

## Connect to a Mac

1. Run this version of Local Display on both devices on the same local network. On iPhone or iPad, tap **Continue** under **Find your Mac nearby**, then allow the native prompt. If access is denied, open the app’s page in iOS Settings and enable **Local Network**.
2. Open **Add Device** on both devices. Select the peer on one device. Accept the request on the other, compare both eight-digit codes, and confirm the match on both devices.
3. On the Mac, select the mobile device in **Displays** and start **Extend My Desktop** or **Mirror My Desktop**. Start with 720p at 60 Hz. The receiver opens after you accept the request. You can opt in to automatic acceptance from trusted hosts in mobile Settings.
4. Tap the video to show controls. Choose **Disconnect** to end the session. Use the Mac’s mouse and keyboard to interact with the desktop. Keep Local Display in the foreground on the mobile device. Backgrounding withdraws the receiver and closes its stream.

For an extended session, use the Mac’s Arrangement page or native Displays settings to locate the added screen. Move a text or browser window onto it using the Mac. Test scrolling and dragging at each resolution. Save the sampled statistics from Settings to compare builds, and use the Mac’s native Displays settings to verify the virtual screen is gone after disconnect. The diagnostic export is local and user-initiated.

## Receiver architecture and measurements

`display-receiver` is the same library used by both desktop apps. It owns authenticated session startup, control, video delivery, keyframe gating, reconnection, shared statistics sampling, and Stop/Stopped handling. `display-ios` owns the foreground service and provides a narrow C ABI. The Swift layer owns the app lifecycle, Bonjour and UI. Swift receives borrowed AVCC video, SPS, and PPS slices during serial native callbacks. It uses the same Rust parser as macOS. The Swift decoder handles public VideoToolbox, leaving Mac-only capture and display frameworks out of the iOS binary.

The decode path requests and checks hardware H.264 support on physical devices. A decoded NV12 pixel buffer is handed to a one-frame mailbox. MetalKit uses the IOSurface-backed luma and chroma planes and keeps at most one GPU submission in flight. The view draws on new content or geometry events. SwiftUI does not receive per-frame image updates. The shared control connection carries measured statistics at five-second intervals. Metal submissions count work sent to the GPU. They do not measure panel scan-out or motion-to-photon latency.

Starting with build 2, the local diagnostic export includes `frame_read_intervals` when an interval contains media-read gaps. It reports the count, omitted count, median, p95, p99, and maximum in microseconds. These measurements use the receiver's monotonic clock and include application scheduling between complete reads. Compare moving workloads separately from static content, which can produce long gaps when the desktop does not change.

The initial transport uses IPv4 QUIC for presence and streaming, as on the current desktop host. Bonjour browse and registration use the system stack and existing service types. The advanced manual pairing fallback uses a local IPv4 address and pairing port. It still requires both devices to confirm the code. Recommended native-aspect modes and IPv6-only networks need separate testing.

## Internal TestFlight

Build 0.1.0 (2) has reached **Testing** in the **Personal Testing** internal group. Open TestFlight using the invited Apple Account and update **Local Display**. Apple Silicon Mac availability is off for the app and for this TestFlight group. The build's export declaration identifies standard cryptography implemented by the app. Distribution is scoped to personal internal testing. Keep the source plist's encryption declaration unset until a reusable value is independently established.

Prepare distribution only after real physical discovery, pairing, extended and mirrored playback, statistics, and clean disconnection pass. Keep the development provisioning result distinct from registration of an explicit App Store bundle ID.

1. In the existing Apple Developer team, verify the explicit Local Display bundle ID and the separate App Store Connect record before creating them as needed. Use the existing identity and tester team only. Local development can use an existing wildcard profile.
2. Rebuild the Rust XCFramework with the default Release profile. Set a new build number and archive the Xcode Release scheme for a generic iOS device. Verify the signing and contained frameworks and validate the archive in Organizer.
3. Review App Store Connect’s privacy declarations and encryption questions against the distributed binary. Rustls uses the bundled AWS-LC crypto provider for TLS 1.3 and QUIC. The app also uses certificate pinning and authenticated local pairing. The development plist leaves the export compliance answer unset pending factual review. [Apple encryption export guidance](https://developer.apple.com/documentation/security/complying-with-encryption-export-regulations) · [Beta build export compliance](https://developer.apple.com/help/app-store-connect/test-a-beta-version/provide-export-compliance-information-for-beta-builds)
4. Use **TestFlight Internal Only** in Organizer. After upload and processing, check the exact build number, compliance status, and internal tester availability in App Store Connect. Install the build using TestFlight on the same Apple Developer account assigned to the internal group. [Apple upload options](https://developer.apple.com/documentation/xcode/distributing-your-app-for-beta-testing-and-releases) · [Internal testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers)

See [current status](STATUS.md) and [compatibility](COMPATIBILITY.md) for the evidence from this development pass.
