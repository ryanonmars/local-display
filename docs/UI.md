# Desktop interface

Local Display uses GPUI for its control window and keeps the platform's native window chrome. The sidebar leads to **Displays**, **My Devices**, and **Settings**. The interface uses warm neutral surfaces, a copper accent for actions and selection, and text with a dot for device status.

## Design system

The shared tokens and components live in [`desktop/design.rs`](../crates/app-desktop/src/desktop/design.rs). The palette defines background, sidebar, surface and elevated roles. Text has primary, secondary and muted colors. Accent, selection tint and semantic status colors have light and dark values. **System** follows the native window appearance. **Light** and **Dark** apply the corresponding content palette explicitly.

The main window opens at 800 × 540 logical points and resizes to 640 × 460. The sidebar is 164 points wide. Typography uses the platform font at 23 points for page titles, 14 for section headings, 13 for body text and 11–12 for supporting text. Standard buttons are 32 points high, navigation rows are 33 and preference rows start at 38. Control and panel radii are 7 and 10 points. The inline SVG illustrations and connected-display mark are original project assets. GPUI renders them at the window's scale. Shared buttons, status indicators, grouped settings and device rows, empty states, and alerts use consistent spacing and focus styles. Tab moves between controls, Enter or Space activates a focused control, and Escape dismisses the current dialog. Pairing and connection setup open in a sheet over the originating page. Tab stays inside the sheet, and Escape or clicking outside dismisses it. GPUI 0.2.2 exposes native window controls to macOS accessibility. The app-drawn controls currently support mouse and keyboard interaction.

The macOS receiver displays the GPU-backed image independently of the control window. Move the pointer near the bottom of the video or press Tab to show controls. Double-click or press F to toggle fullscreen and I to show statistics. The statistics report scene rate, bitrate, network RTT, skipped frames and available timing samples. The Windows receiver keeps its native Direct3D window and Alt+Enter fullscreen shortcut. [Receiver architecture](ARCHITECTURE.md#windows-receive-path-and-native-resource-ownership)

## Device workflows

- **Displays** shows reachable, compatible devices after exact mutual authentication. Choose **Connect…** to open compact connection setup. Extend and Mirror have separate icons. The receiver selects output resolution and refresh rate. Connection status and controls stay with the selected device. The receiver’s Stats disclosure shows sampled submission rate, bitrate, and QUIC RTT.
- **My Devices** includes offline devices. Open device details from the row to assign a local nickname or forget the trust relationship on this installation.
- **Add Device** opens a temporary pairing sheet. Open it on both computers and approve the eight-digit match on both screens. Paired and available devices appear automatically.
- **Settings** uses grouped preference rows for the device name, appearance, and display defaults. On macOS, **Privacy & security** shows Screen Recording status. The separate **Diagnostics** view contains the local Mac test, manual connection, and build information.

Upgrade both computers to use automatic availability. The redesigned app reads existing trust records, so previously paired devices keep their local trust. A peer running the earlier build needs to upgrade before it can answer the availability check.

See the [discovery lifecycle](ARCHITECTURE.md#device-availability-and-trusted-devices) and [trust model](SECURITY.md#device-identity-and-trust).

## Design preview

Launch a separate preview instance of the built macOS bundle.

```sh
open -n -a "$PWD/target/dev/Local Display.app" --args --design-preview
```

From a development checkout, use `cargo run --locked -p display-desktop -- --design-preview`. Choose one of the 28 scenarios in the toolbar below the workspace, or use the arrow buttons to step through them. Use the appearance button to switch between System, Light, and Dark. The window adds 36 points for the toolbar to preserve the production viewport. Command–0 on macOS or Ctrl–0 on Windows toggles between the default and minimum layout sizes. Command–Shift–P on macOS or Ctrl–Shift–P on Windows shows or hides the toolbar. Replay or Command–R (Ctrl–R on Windows) runs the selected transition again. The Motion control toggles reduced motion for the preview. Scenarios include device availability, pairing, connection and permission states, device details, revocation, and receiver controls and statistics.

The preview creates only in-memory fixtures and renders them through the application views. Preview interactions update those fixtures for the life of the process. It uses no live networking, virtual displays, permission requests, trust storage or user preference writes. Preview statistics are simulated. Use the [compatibility matrix](COMPATIBILITY.md) for native and physical verification.

## Motion

GPUI 0.2.2 renders the connection illustration with cached vector icons and small GPU-painted paths and quads. The 1.3-second pulse runs during pairing confirmation and connection establishment while the control window is active. The pulse requests at most one frame every 42 ms. Successful connections settle after a 300 ms confirmation. An interrupted connection remains static until the session reports a new state. Navigation, sheets, and disclosures use short opacity reveals. Hover and pressed feedback use GPUI’s immediate styles.

The production UI follows AppKit’s Reduce Motion preference on macOS and queries client-area animations on Windows. Reduced Motion keeps the same states and actions with stationary illustrations. Preview settings affect only the preview process. [GPUI animation API](https://docs.rs/gpui/0.2.2/gpui/struct.Animation.html) · [AppKit Reduce Motion](https://developer.apple.com/documentation/appkit/nsworkspace/accessibilitydisplayshouldreducemotion) · [Windows client-area animations](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation)
