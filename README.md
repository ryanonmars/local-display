# Local Display

Local Display turns a nearby device into a mirrored or extended Mac display over a local network. The Mac creates a separate desktop for Extend, so you can move windows onto it from your usual keyboard and mouse. The desktop app uses native GPUI controls and a shared Rust streaming engine.

![Local Display showing display arrangement in its built-in design preview](assets/docs/arrangement.jpg)

## Releases and compatibility

| Platform | Availability |
| --- | --- |
| Apple Silicon Mac | Stable 0.1.0 (3), signed and notarized. The Mac hosts Extend and Mirror. Mac receiving was verified with real content in native same-Mac tests. |
| iPhone and iPad | Local Display 0.1.0 (5) in internal TestFlight. Physical iPhone and iPad verified receiving an extended or mirrored Mac desktop. |
| Windows 11 x64 | Receiver previews. Earlier physical tests verified a Mac extended desktop, with visible frame drops. Windows receiving and hosting remain in development. |
| Intel Mac | Earlier compilation checks. Runtime and distribution are unqualified. |

Mobile screen sharing remains in development. Linux hosting and receiving and Android receiving are future work. See the [compatibility record](docs/COMPATIBILITY.md) for measured coverage.

## Install and connect

1. **Mac.** Download the notarized DMG for Apple Silicon, open it, and drag Local Display into Applications. Open the app and follow Screen Recording onboarding when you first share a display. The app offers signed automatic update checks and a manual **Check for Updates**. Update checks are optional. [macOS release](https://github.com/ryanonmars/local-display/releases/tag/v0.1.0)
2. **iPhone or iPad.** Open TestFlight with the Apple Account invited to **Personal Testing**. Keep **Local Display 0.1.0 (5)**. Leave the receiver in the foreground while using the Mac display. [Mobile setup](docs/IOS.md)
3. **Windows preview.** Extract the full ZIP before starting `display-desktop.exe`. Use the GPU vendor driver, and install the Media Feature Pack if you use Windows 11 N. [Windows x64 preview](https://github.com/ryanonmars/local-display/releases/tag/v0.1.0-preview.3) · [Microsoft Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n)

On each device choose **Add Device**, check that the eight-digit code matches, and approve it on both. Select **Extend** or **Mirror** on the Mac. Use **Arrangement** to position the extension next to your other displays. Paired devices can rediscover each other without repeating first-time pairing.

Both devices must be able to reach each other over the local network. Wi-Fi and IP-capable wired streaming have been verified with Apple mobile receivers on the tested routes. Guest networks and client isolation can prevent discovery or connections. Normal Apple wireless activity can coincide with delivery gaps under load.

## Security and privacy

Discovery supplies connection hints. Explicit pairing establishes device trust, and sessions use authenticated encrypted QUIC with pinned device identities. Streaming and pairing work without an internet connection or account. Software update checks are optional and use the internet when enabled. [Architecture](docs/ARCHITECTURE.md) · [Security](docs/SECURITY.md)

Report suspected vulnerabilities privately to the repository owner. If you need a private contact, ask for one in an issue without describing the vulnerability. Keep private keys, device identities, addresses, diagnostic logs, and desktop captures out of public issues.

## Development

On macOS, select full Xcode and install Rustup. The development app has a separate identity and data directory.

```sh
scripts/build-macos-dev-app.sh
open "$PWD/target/dev/Local Display Dev.app"
```

Use `--design-preview` to explore the interface using synthetic data. See the [local build guide](docs/BUILDING.md), [mobile build guide](docs/IOS.md), and [Windows development handoff](docs/WINDOWS.md).

The source remains under its existing copyright terms. For public bug reports, include the platform and version, connection direction and steps to reproduce with synthetic content. Review [AGENTS.md](AGENTS.md) before contributing, and include relevant validation results with changes.
