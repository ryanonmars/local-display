# Archived Apple TV receiver

Apple TV development was paused after physical bring-up and characterization. The app, build wiring, and receiver experiments are recoverable from the local Git branch `archive/tvos-2026-12-13` at commit `e9f055edd4ff62377b2d56c41db9accf2c126cc8`. The branch is maintained locally. The prototype used native Bonjour, authenticated pairing, the shared Rust streaming engine, hardware H.264 decode, and Metal rendering.

Active builds ignore the retired discovery and presence values. Existing paired-device records for the prototype remain on disk for rollback and are hidden from current device lists. Other trusted devices use the same certificate pins and metadata.

## Rendering and delivery

- Isolated Metal display-link trials on the first-generation Apple TV 4K and Apple TV HD produced approximately 60 unique presentations per second on steady sources. Paired test arrivals reached 59.4–59.9 with bounded playout. These measurements used positive Metal presentation reports. Panel timing was outside the measurement.
- On the HD, 60 seconds of recorded arrival times yielded 34.93 presentations/s with the latest-frame mailbox. Adaptive buffering yielded 40.47/s and shortened p95 presentation gaps from 166.82 to 50.05 ms. P95 picture age rose from 48.06 to 62.08 ms. P95 cursor offer-to-layer updates stayed below 1 ms. A one-extra-picture Metal-link run yielded 40.38/s. Tightening its age limit to 20 ms cut p95 picture age to 52.10 ms and reduced throughput to 37.48/s, with 150.13 ms p95 presentation gaps. These are isolated scheduling results.
- In the live 1080p60 Wi-Fi workload, the HD completed 180 seconds without a deadline or reconnect and showed 19.37 unique presentations/s in the measured window. P95 capture-to-presentation age was 335 ms. Every decoded picture submitted, so packet delivery and decode cadence set the presentation rate in that run. The 4K receiver's separate run ended after about 141 seconds when one feedback receipt missed its deadline. Its longest presentation gap reached 2.44 seconds and p95 picture age was 214 ms. macOS cleaned up both display leases.

## QUIC observations

During the failed 4K run the affected frame took about 2.37 seconds to complete its forward transfer. The receiver decoded it in about 8 ms and queued the feedback receipt in 44 µs. The Mac still exceeded its receipt deadline. The observed interval includes loss recovery, wireless delivery, and scheduling, and the trace could not allocate delay among them. Other forward stalls exhausted the existing 512 KiB stream-credit window. A 1 MiB comparison avoided that specific local write deadline and still encountered a session timeout.

In a pinned QUIC loopback control, dropping packets for 2.4 seconds in either direction still let the original stream deliver the outstanding frame and receipt within the existing deadline. Live household Wi-Fi results varied substantially across sessions. Preserve transport and presentation timelines and measure both before attributing delayed pictures to the decoder. The isolated queue experiments remained outside the shipping pipeline.
