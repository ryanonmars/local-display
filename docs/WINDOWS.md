# Windows development handoff

Windows receiving is a preview. The native x64 desktop app receives H.264 using Media Foundation and renders with Direct3D 11/DXGI. An earlier native MSVC build verified the GUI, hardware decode, authenticated pairing, and actual receipt of an independent Mac desktop over Wi-Fi. The current code has passed GNU LLVM cross-target builds. Renew native MSVC and physical testing before judging the current build. [Windows receiver procedure](testing/windows-receiver.md) · [Physical results](testing/test-results.md#physical-mac-to-windows-wi-fi)

## Previous physical measurements

The 720p/60 extended desktop displayed ordinary windows, cursor movement, and video for ten minutes, with expected display removal when the receiver closed. The higher modes negotiated at 60 Hz. During sampled playback, Windows reported the following averages.

| Mode | Decoded frames/s | DXGI submissions/s | Mean decoder turnaround |
| --- | ---: | ---: | ---: |
| 720p/60 | 36.8 | 32.7 | 138.3 ms |
| 1080p/60 | 35.0 | 32.0 | 115.5 ms |
| 1440p/60 | 31.3 | 20.3 | 332.6 ms |

Historical decoder turnaround includes input scheduling, Media Foundation calls, and time to collect output. DXGI acceptance reports when work is submitted to the graphics stack. Panel timing and input-to-photon latency still need measurement. The user saw inconsistent responsiveness and frame drops. Host logs separately show capture near 30 frames/s in some windows and substantial QUIC writes waiting at 1440p, so the observed throughput has upstream and downstream limits.

## Shared baseline to carry forward

The Mac host now has bounded capture reservations, negotiated decoder receipts and recovery on eligible peers, and independent cursor capability with a compatibility path for older receivers. Preserve explicit capability negotiation, pinned QUIC identities, bounded queues, and reference-safe recovery. Verify which capabilities the current Windows receiver negotiates during the first run. Shared transport tests cover ordered feedback, session shutdown, recovery and directional packet loss. The macOS host and Apple receiver work also provide reproducible measures of frame age and delivery gaps. Carry these measurement distinctions into Windows before changing decoder or queue policy. [Architecture](ARCHITECTURE.md) · [Windows pipeline comparisons](testing/windows-streaming-comparison.md)

## Native build and package

Use an **x64 Native Tools Command Prompt for VS** with Rustup, Git, and the **Desktop development with C++** workload. Include MSVC x64 tools, the C++ CMake tools and a Windows 11 SDK with `rc.exe` and `fxc.exe`. Use current GPU-vendor drivers. Windows N needs the Media Feature Pack, and the system may request Microsoft's x64 Visual C++ Redistributable. [Build guide](BUILDING.md#windows-x86-64) · [Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n)

```bat
rustup toolchain install 1.100.1-x86_64-pc-windows-msvc --profile minimal --component clippy --component rustfmt
cargo +1.100.1-x86_64-pc-windows-msvc build --workspace --locked --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\debug\windows-probe.exe
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe --smoke-test
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe
```

For a local preview ZIP, use a clean checkout and reviewed third-party notices. Select an unused preview number. The following is an example for preview 5.

```bat
python scripts\release.py windows-package --preview 5 --notices "C:\path\to\reviewed-notices.txt"
```

The packager builds the native MSVC GUI executable, checks PE architecture, local build paths and Authenticode status, and writes the ZIP and SHA-256 sidecar under `target/releases/windows-v0.1.0-preview.5` for this example. Test the extracted ZIP on the Windows PC and review the payload before requesting release approval. The native test procedure has separate decode-only, Direct3D, combined, and transport replay commands. [Repeatable receiver tests](testing/windows-receiver.md)

## Next Windows pass

1. Repeat the same 720p, 1080p, and 1440p workloads on the Mac and native Windows peer. Record the GPU and driver, negotiated mode, actual interface, received frame intervals, and shutdown. Preserve a minimally instrumented control run.
2. Isolate capture and transport with replay and separate Media Foundation wait from decode execution. Correlate input IDs with accepted DXGI submissions and physical output. Quantify startup, idle-to-motion, repeated cleanup, and sleep and reconnect behavior before calling performance ready.
3. Start Windows hosting after receiver requalification. Hosting needs a native capture and consent flow, hardware encoding, and tested cleanup. Desktop extension additionally needs an IddCx virtual display driver, WDK builds, signed packages, and installation and removal verification with signature enforcement enabled.
