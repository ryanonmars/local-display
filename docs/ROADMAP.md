# Roadmap

Local Display is wireless-first. Validate discovery, pairing, and streaming over Wi-Fi for the initial release. Standard Ethernet and other IP-capable wired interfaces use the same authenticated transport. Dedicated direct USB-C is optional and will be revisited if wireless performance proves insufficient.

1. Verify the Windows receiver on a physical x64 laptop, starting with paired 720p/60 true extension from a Mac over Wi-Fi. Exercise first-time trust, revocation, DNS-SD, manual IP, reconnect and sleep recovery. Test sustained frame rates, latency, text clarity, memory growth, slow receivers and packet loss. Check standard Ethernet using the same IP transport.
2. Profile 4K capture and encoder backpressure with a signed release build and separate peers. Resolve the remaining pinned GPUI display-link retention and rerun the native teardown check. Use the sustained workload to compare bitrate, text clarity and presentation.
3. Bring up Windows x64 on a Windows machine. Verify GPUI, the native capture permission workflow, WGC/DXGI, Media Foundation hardware transforms and D3D11. With authorization, test display topology, capture, installation and cleanup using a reviewed, properly signed IddCx driver.
4. Verify all four desktop pairings for extended mode, mirror, display configuration, HiDPI, lifecycle, fullscreen and reconnect. Finish diagnostics, security review, signing and offline installation instructions.

## Current receiver milestone

The receiver build comes before Windows host capture and IddCx. First verify real Mac-to-Windows Wi-Fi streaming at 720p on a physical Windows 11 x64 laptop. Check the hardware decoder and GPU presentation, discovery and manual IP, then measure the same workload at 1080p and test reconnection. Installer signing, release packaging, and the Windows extended host follow their own verification.
