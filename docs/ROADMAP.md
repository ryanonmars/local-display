# Roadmap

## Everyday-use baseline

Use the notarized macOS 0.1.0 (3) release and the internal Local Display TestFlight 0.1.0 (5) receiver for iPhone and iPad. The current pause is for normal work with these builds. Keep pairing, display preferences, and stable streaming behavior intact. [Current baseline](STATUS.md) · [Compatibility](COMPATIBILITY.md)

## Windows

Resume with a native Windows 11 x64 MSVC build and physical receiver testing. Reproduce capture, delivery, decode, and presentation timing on the same workload before adjusting the pipeline. Keep downloads labeled preview until the new build passes physical testing. Windows capture and extended-display hosting still require platform integration and signing work. [Windows handoff](WINDOWS.md)

## Other development

Mobile screen sharing is incomplete. Linux hosting and receiving and Android receiving are future work. Recheck actual platform and device capabilities before expanding the supported matrix.
