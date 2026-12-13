# Local Display

Local Display turns a nearby device into a mirrored or extended Mac display over a local network. The Mac creates a separate desktop for Extend, so you can move windows onto it from your usual keyboard and mouse. The desktop app uses native GPUI controls and a shared Rust streaming engine.

![Local Display showing display arrangement in its built-in design preview](assets/docs/arrangement.jpg)

## Compatibility

| Direction | Status |
| --- | --- |
| Apple Silicon Mac → iPhone or iPad | Native receiver. Build 5 ran on physical iPhone and iPad hardware and reached internal TestFlight. |
| Apple Silicon Mac → Apple Silicon Mac | Native host and receiver. Extend and Mirror verified in same-Mac loopback. |
| Apple Silicon Mac → Windows 11 x64 | Receiver preview. Earlier hardware runs verified a real extended desktop. Playback showed visible drops, and the current build awaits physical retesting. |
| Intel Mac | Earlier compilation checks. Current runtime and distribution remain unqualified. |
| Mac → Apple TV | In development. |
| Linux and Windows hosting | Unsupported. |

Wi-Fi and IP-capable wired connections use the same transport. Both devices need to reach each other on the local network. Guest networks and client isolation can prevent discovery or connections. Apple wireless coexistence can cause intermittent delivery gaps under load. Ethernet is an option where available.

## Downloads and setup

[GitHub Releases](https://github.com/ryanonmars/local-display/releases) lists historical Windows portable previews. Extract the ZIP before running the GUI executable. Use the GPU vendor driver and install the Media Feature Pack if you use Windows 11 N. [Microsoft Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n)

Direct macOS distribution is pending. When an approved signed and notarized DMG is available, open it and drag Local Display into Applications. To send from a Mac, follow the app's Screen Recording onboarding. Install the iPhone or iPad build in TestFlight if you have an invitation to the internal Personal Testing group.

Choose **Add Device**, check that the eight-digit code matches on both devices, and approve it on both. Choose **Extend** or **Mirror** on the Mac. Use **Arrangement** to place an extended desktop relative to your other displays.

## Security and privacy

Discovery supplies connection hints. Explicit pairing establishes device trust, and sessions use authenticated encrypted QUIC with pinned device identities. Streaming and pairing work without an internet connection or account. Software update checks are optional and use the internet when enabled. [Architecture](docs/ARCHITECTURE.md) · [Security](docs/SECURITY.md)

Report suspected vulnerabilities privately to the repository owner. If you need a private contact, ask for one in an issue without describing the vulnerability. Keep private keys, device identities, addresses, diagnostic logs, and desktop captures out of public issues.

## Development

On macOS, select full Xcode and install Rustup. The development app has a separate identity and data directory.

```sh
scripts/build-macos-dev-app.sh
open "$PWD/target/dev/Local Display Dev.app"
```

Use `--design-preview` to explore the interface using synthetic data. See the [local build guide](docs/BUILDING.md) for macOS, Windows and validation commands, and the [mobile build guide](docs/IOS.md) for iPhone and iPad.

The source remains under its existing copyright terms. For public bug reports, include the platform and version, connection direction and steps to reproduce with synthetic content. Review [AGENTS.md](AGENTS.md) before contributing, and include relevant validation results with changes.
