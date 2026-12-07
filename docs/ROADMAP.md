# Roadmap

Local Display is wireless-first. Validate discovery, pairing, and streaming over Wi-Fi for the initial release. Standard Ethernet and other IP-capable wired interfaces use the same authenticated transport. Dedicated direct USB-C is optional and will be revisited if wireless performance proves insufficient.

## Interface and trusted devices

The current pass focuses on the GPUI shell, automatic authenticated availability, local trust management, and isolated design previews. Verify the signed Mac app and review the preview states while Windows is unavailable. First retest the redesigned pairing and one extended session when both computers are available. [UI and preview guide](UI.md) · [Compatibility](COMPATIBILITY.md)

## Next streaming milestone

Automatic discovery, eight-digit pairing, and a physical 720p/60 Mac-to-Windows extended session passed. The user reported visible drops and inconsistent responsiveness. The higher modes negotiated 60 Hz and presented an average of 32.0 FPS at 1080p and 20.3 FPS at 1440p during the sampled video. [Physical test results](testing/test-results.md#physical-mac-to-windows-wi-fi)

1. Reproduce the behavior on the same peers with a repeatable 60 FPS workload. Trace capture and encode cadence, QUIC delivery, Windows Media Foundation queues and turnaround, DXGI presentation, and visible frame cadence. Compare paced local replay with the physical Wi-Fi run and identify where frame gaps and latency accumulate before changing pipeline behavior. [Investigation procedure](testing/windows-receiver.md#next-performance-investigation)
2. Make targeted changes based on the trace, then retest one change at a time. Prioritize sustained, consistently paced 1080p/60 and 1440p/60 on real Wi-Fi, responsive idle-to-motion and scrolling, bounded queues and memory, and repeated start and teardown. Track the intermittent macOS display activation failure separately during repeated starts. Measure input-to-photons latency and repeat the subjective check before calling either mode ready.
3. Expand validation to link interruption, sleep recovery, trust revocation, manual fallback, and standard Ethernet. Keep 4K profiling, Windows hosting and IddCx, mobile support, and other feature work deferred until the 1080p/60 and 1440p/60 receiver milestone is met.

Later desktop work includes the macOS GPUI display-link retention regression, Windows capture consent and authorized signed-driver validation, the remaining host and receiver combinations, release signing, and offline installation.
