# Desktop interface

Local Display uses GPUI for its control window and keeps the platform's native window chrome. The sidebar leads to **Displays**, **Arrangement**, **My Devices**, and **Settings**. The interface uses warm neutral surfaces, a copper accent for actions and selection, and text with a dot for device status.

## Design system

The shared tokens and components live in [`desktop/design.rs`](../crates/app-desktop/src/desktop/design.rs). The palette defines background, sidebar, surface and elevated roles. Text has primary, secondary and muted colors. Accent, selection tint and semantic status colors have light and dark values. **System** follows the native window appearance. **Light** and **Dark** apply the corresponding content palette explicitly.

The main window opens at 800 × 540 logical points and resizes to 640 × 460. The sidebar is 164 points wide. Typography uses the platform font at 23 points for page titles, 14 for section headings, 13 for body text and 11–12 for supporting text. Standard buttons are 32 points high, navigation rows are 33 and preference rows start at 38. Control and panel radii are 7 and 10 points. The inline SVG illustrations and connected-display mark are original project assets. GPUI renders them at the window's scale. Shared buttons, status indicators, grouped settings and device rows, empty states, and alerts use consistent spacing and focus styles. Tab moves between controls, Enter or Space activates a focused control, and Escape dismisses the current dialog. Pairing and connection setup open in a sheet over the originating page. Tab stays inside the sheet, and Escape or clicking outside dismisses it. GPUI 0.2.2 exposes native window controls to macOS accessibility. The app-drawn controls currently support mouse and keyboard interaction.

The macOS receiver displays the GPU-backed image independently of the control window. Move the pointer near the bottom of the video or press Tab to show controls. Double-click or press F to toggle fullscreen and I to show statistics. The statistics report scene rate, bitrate, network RTT, skipped frames and available timing samples. The Windows receiver keeps its native Direct3D window and Alt+Enter fullscreen shortcut. [Receiver architecture](ARCHITECTURE.md#windows-receive-path-and-native-resource-ownership)

## Device workflows

- **Displays** shows reachable, compatible devices after exact mutual authentication. Select a device in the grouped list to feature it in the connection card. The illustrations show connection state, while **Arrangement** shows screen positions. Choose **Connect…** to set the mode, resolution, and refresh rate. The receiver’s **Stats** disclosure shows sampled submission rate, bitrate, and QUIC RTT.
- **My Devices** includes offline devices. Open device details from the row to assign a local nickname or forget the trust relationship on this installation.
- **Add Device** opens a temporary pairing sheet. Open it on both computers and approve the eight-digit match on both screens. Paired and available devices appear automatically.
- **Settings** uses grouped preference rows for the device name, appearance, and display defaults. On macOS, **Privacy & security** shows Screen Recording status. The separate **Diagnostics** view contains the local Mac test, manual connection, and build information.

Upgrade both computers to use automatic availability. The redesigned app reads existing trust records, so previously paired devices keep their local trust. A peer running the earlier build needs to upgrade before it can answer the availability check.

See the [discovery lifecycle](ARCHITECTURE.md#device-availability-and-trusted-devices) and [trust model](SECURITY.md#device-identity-and-trust).

## Display arrangement

Open **Arrangement** from the sidebar at any time or choose **Arrange Displays** from an active connection card. On macOS, a background worker reads Quartz display bounds while the page is visible, including physical displays when no session is running. The canvas represents logical desktop coordinates. Select a display to see its role, backing-pixel resolution, and nominal refresh rate when Quartz reports it. The active Local Display extension is identified by the exact display ID being captured. Coincident system mirrors share a rectangle with separately selectable display details. A Local Display mirror session uses the source display’s existing position. Displays without an available model name use a built-in or numbered label.

Production arrangement is read-only while intermittent macOS virtual display activation and cleanup remain under investigation. **Display Settings…** opens the native macOS Displays pane. The Windows production page currently has no native geometry source. [Quartz display bounds](https://developer.apple.com/documentation/coregraphics/cgdisplaybounds%28_%3A%29) · [macOS Displays settings](https://support.apple.com/en-gb/guide/mac-help/-mh40768/mac) · [Prior macOS activation evidence](testing/test-results.md#mac-restart-during-follow-up-mode-checks)

## Design preview

Launch a separate preview instance of the built macOS bundle.

```sh
open -n -a "$PWD/target/dev/Local Display.app" --args --design-preview
```

From a development checkout, use `cargo run --locked -p display-desktop -- --design-preview`. Choose one of the 40 scenarios in the toolbar or step through with the arrow buttons. The window adds 36 points for the toolbar to preserve the production viewport. Command–0 on macOS or Ctrl–0 on Windows toggles between default and minimum sizes. Command–Shift–P or Ctrl–Shift–P shows or hides the toolbar. **Replay** or Command–R (Ctrl–R on Windows) replays the selected transition. The appearance and motion controls let you compare light, dark, and reduced motion.

Arrangement fixtures include each side, partial offsets, multiple host and remote displays, portrait and HiDPI displays, mirroring, and a single host display. Drag a display to snap along another display’s edge. The copper guide shows the shared edge, and the canvas fits the finished layout after release. Focus a rectangle and use the arrow keys to dock it or Shift with an arrow key to nudge it. Escape cancels an in-progress drag. Reduced Motion applies the finished layout immediately. Replay restores the fixture.

The preview creates only in-memory fixtures and renders them through the application views. Preview interactions update those fixtures for the life of the process. It uses no live networking, virtual displays, permission requests, trust storage or user preference writes. Preview statistics are simulated. Use the [compatibility matrix](COMPATIBILITY.md) for native and physical verification.

## Motion

GPUI 0.2.2 caches the original laptop, monitor, and generic display artwork from embedded SVG assets. A GPU-painted copper pulse moves between the illustrations during pairing confirmation and connection establishment while the control window is active. It requests frames at 42 ms intervals while visible and rests for 440 ms between passes. Pairing confirmation and live sessions use distinct success indicators. Successful connections settle after a 300 ms confirmation, and interruption returns the link to a static state. Navigation, sheets, and disclosures use short opacity reveals.

The production UI follows AppKit’s Reduce Motion preference on macOS and queries client-area animations on Windows. Reduced Motion keeps the same states and actions with stationary illustrations. Preview settings affect only the preview process. [GPUI animation API](https://docs.rs/gpui/0.2.2/gpui/struct.Animation.html) · [AppKit Reduce Motion](https://developer.apple.com/documentation/appkit/nsworkspace/accessibilitydisplayshouldreducemotion) · [Windows client-area animations](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation)


## Apple mobile receiver

SwiftUI uses compact tabs on iPhone and an adaptive sidebar on iPad. Shared visual cues include the copper accent, computer illustrations, grouped controls and Reduce Motion. The mobile experience leads with readiness and incoming offers. Add Device opens a temporary sheet, and the fullscreen receiver reveals its controls on tap. Mobile design previews run without live services. [Mobile usage and previews](IOS.md)
