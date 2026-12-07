# 0001. Native desktop controls and platform-owned video

Status: accepted for the first development slice. Production display adapters remain subject to native tests.

Use Rust 1.100.1, a workspace lockfile and GPUI 0.2.2 pinned exactly. That GPUI release builds on the development Mac and exposes native window handles. Defer GPUI Component until the controls need functionality its API supplies. Native Metal and Direct3D receiver windows permit their own surface configuration, fullscreen behavior and presentation clock. The transport and protocol do not depend on either renderer.

Use process-owned `CGVirtualDisplay` on macOS as an isolated runtime-checked experiment. Public CoreGraphics enumeration verifies the topology and removal. Use public ScreenCaptureKit and VideoToolbox for capture and codec. On Windows evaluate a signed IddCx driver and first test app-side WGC against the resulting monitor. Use DXGI or an explicitly designed driver-frame bridge only when native tests show WGC limitations. Production signing and compatibility are separate workstreams.

Use QUIC/TLS over existing IP interfaces for Ethernet and wireless, with DNS-SD and manual IP routing. Direct-interface preference requires route/link verification and remains open. The current reliable control channel provides a bounded, mutually authenticated baseline. Video delivery is an experiment for QUIC DATAGRAM and a bounded fragmented path. Compare it against short-lived reliable streams under loss and jitter before choosing. Keep benchmark data independent of Duet.

TLS uses Rustls 0.23 with AWS-LC and explicit per-pair trust, TLS 1.3 and application protocol selection. Certificate generation uses rcgen. Production storage and pairing UX are separate work. No application data is available from the transport until an exact expected certificate is checked.
