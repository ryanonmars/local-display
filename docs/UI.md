# Desktop interface

Local Display uses GPUI for its control window and keeps the platform's native window chrome. The sidebar leads to **Displays**, **My Devices**, and **Settings**. The interface uses warm neutral surfaces, a copper accent for actions and selection, and text with a dot for device status.

## Design system

The shared tokens and components live in [`desktop/design.rs`](../crates/app-desktop/src/desktop/design.rs). The palette defines background, sidebar, surface and elevated roles. Text has primary, secondary and muted colors. Accent, selection tint and semantic status colors have light and dark values. **System** follows the native window appearance. **Light** and **Dark** apply the corresponding content palette explicitly.

Typography uses the platform font at 26 logical pixels for screen titles, 15 for section headings and 13 for supporting text. Controls use a 10-pixel radius and panels use 16. The sidebar starts at 176 logical pixels, and spacing follows GPUI's four-pixel steps with optical adjustments around illustrations and headings. The inline SVG illustrations and connected-display mark are original project assets. GPUI renders them at the window's scale. Shared buttons, status indicators, settings rows, empty states and alerts establish consistent spacing, hover, pressed and focus styles. Tab moves between controls, Enter or Space activates a focused control, and Escape dismisses the current dialog. Dialogs use a 125 ms reveal. GPUI 0.2.2 exposes the native window and its controls to macOS accessibility, with app-drawn controls currently limited to visual and keyboard interaction.

The macOS receiver displays the GPU-backed image independently of the control window. Move the pointer near the bottom of the video or press Tab to show controls. Double-click or press F to toggle fullscreen and I to show statistics. The statistics report scene rate, bitrate, network RTT, skipped frames and available timing samples. The Windows receiver keeps its native Direct3D window and Alt+Enter fullscreen shortcut. [Receiver architecture](ARCHITECTURE.md#windows-receive-path-and-native-resource-ownership)

## Device workflows

- **Displays** shows reachable, compatible devices after exact mutual authentication. Choose **Connect…** to select a mode. Choose the output resolution and refresh rate on the receiving computer.
- **My Devices** includes offline devices. Open device details to assign a local nickname or forget the trust relationship on this installation.
- **Add Device** opens a temporary pairing window. Open it on both computers and approve the eight-digit match on both screens. Paired and available devices appear automatically.
- **Settings** stores the device name, appearance, and default display mode. On macOS, **Privacy & security** shows Screen Recording status. **Advanced** contains troubleshooting tools such as the local Mac test and manual connection.

Upgrade both computers to use automatic availability. The redesigned app reads existing trust records, so previously paired devices keep their local trust. A peer running the earlier build needs to upgrade before it can answer the availability check.

See the [discovery lifecycle](ARCHITECTURE.md#device-availability-and-trusted-devices) and [trust model](SECURITY.md#device-identity-and-trust).

## Design preview

Launch a separate preview instance of the built macOS bundle.

```sh
open -n -a "$PWD/target/dev/Local Display.app" --args --design-preview
```

From a development checkout, use `cargo run --locked -p display-desktop -- --design-preview`. Choose a scenario in the sidebar's **Design preview** menu or use the arrow buttons to step through scenarios. Use the preview appearance button to switch between System, Light, and Dark. Press Command–0 on macOS or Ctrl–0 on Windows to toggle the compact window size. Scenarios include device availability, pairing, the connection and permission states, device details, revocation, and receiver controls and statistics.

The preview creates only in-memory fixtures and renders them through the application views. Preview interactions update those fixtures for the life of the process. It uses no live networking, virtual displays, permission requests, trust storage or user preference writes. Preview statistics are simulated. Use the [compatibility matrix](COMPATIBILITY.md) for native and physical verification.
