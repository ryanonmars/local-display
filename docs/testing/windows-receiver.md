# First Mac-to-Windows Wi-Fi test

Build the receiver and its capability probe on Windows using the [Windows 11 x64 instructions](../../README.md#windows-11-x64). Build the current signed macOS developer bundle with the same signing identity used for the Screen Recording grant. Both devices need the interactive pairing build.

## Windows prerequisites

Use Windows 11 x64, a normal desktop login, and the GPU vendor driver. Windows 11 N needs the optional Microsoft Media Feature Pack and a restart. Receiving uses Windows system libraries including Media Foundation, Direct3D, and ICU. The app can use a registered hardware H.264 transform or the Windows decoder with D3D11 DXVA. The capability probe counts registered hardware transforms. If a receive session reports a decoder error, save the error and probe output. [Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n) · [Windows ICU](https://learn.microsoft.com/en-us/windows/win32/intl/international-components-for-unicode--icu-) · [D3D11 video decoding](https://learn.microsoft.com/en-us/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation)

From the repository root in PowerShell, enter the native build output folder and run these checks. If using the earlier cross-built ZIP, run the same executables from its extracted folder.

```powershell
Set-Location .\target\x86_64-pc-windows-msvc\debug
.\windows-probe.exe
.\display-desktop.exe --smoke-test
```

The first probes D3D11 and registered codecs and also checks capture capabilities for future host work. The receiver itself does not request screen capture access. The second checks that the GPUI window and native fonts initialize, then exits.

## Pair the two computers

Open Local Display on both computers while connected to the same Wi-Fi network. In **Nearby devices** on Windows, select **Pair** beside your Mac. On the Mac, select **Continue** for the request from Windows. Compare both eight-digit codes directly on the two screens. Select **Codes match** on both only if all digits match.

## Start an extended session

1. On the Mac, select **Use** beside the paired Windows computer, then select **Extend** under **Host a display**. Review the normal macOS Local Network or Screen Recording prompt if one appears.
2. On Windows, select **Use** beside the paired Mac. Leave the receiver at 1280×720 and 60 Hz, then select **Extend**.
3. In Mac Display Settings, confirm that **Local Display** is separate from the physical display. Move a TextEdit window onto it and check static text, scrolling, window motion, and local video on Windows.
4. Use **Alt+Enter** in the Windows video window for fullscreen and **Esc** to return to windowed mode. Close the video window or select **Disconnect** to end the session. Verify the temporary display disappears on the Mac. After 720p passes, reconnect at 1080p and then 1440p.

Normal discovery uses IPv4 DNS-SD on the local network. If discovery is unavailable, **Manual connection** on Windows can use the Mac's Wi-Fi address and port 45820 with an existing paired identity. A separate terminal workflow is available for diagnosis.

## Terminal diagnostics

To reproduce the developer certificate exchange, export a public certificate on each computer. On the Mac, run from the repository:

```sh
LD_APP="$PWD/target/dev/Local Display.app"
"$LD_APP/Contents/MacOS/display-desktop" --pair export "$PWD/target/dev/mac-device.der"
```

On Windows, from the folder containing `display-desktop.exe`, run the export command.

```powershell
.\display-desktop.exe --pair export .\windows-device.der
```

Copy only the two DER files to the opposite computers over a transfer method you control. Keep each displayed SHA-256 fingerprint visible. If needed, show it again with `--pair fingerprint`.

On the Mac, import the Windows certificate using the full fingerprint from the Windows screen:

```sh
"$LD_APP/Contents/MacOS/display-desktop" --pair trust windows "$PWD/target/dev/windows-device.der"
```

On Windows, import the Mac certificate using the full fingerprint from the Mac screen:

```powershell
.\display-desktop.exe --pair trust mac .\mac-device.der
```

The label is local. macOS Keychain and Windows DPAPI protect private identity material. The DER files and displayed fingerprints contain public data. Repeating the import with different certificate data under an existing label requires explicitly removing that pin. Use `--pair list` or `--pair forget LABEL` to inspect or revoke trust.

### Direct-IP diagnostic session

On the Mac, find the Wi-Fi IPv4 address in System Settings → Wi-Fi → Details → TCP/IP. Substitute it for the example below. Launch the signed host through Launch Services so macOS attributes Screen Recording to the app:

```sh
LD_HOST=192.168.1.20
open -n -a "$LD_APP" --stderr "$PWD/target/dev/mac-wireless-host.log" \
  --args --host "$LD_HOST:45820" windows extend
tail -f "$PWD/target/dev/mac-wireless-host.log"
```

Wait for **host is ready for its paired receiver**. If macOS requests Local Network access, review the normal prompt for Local Display. Manual IP avoids dependence on multicast discovery.

On Windows, run the GUI with local logs:

```powershell
.\display-desktop.exe 2> .\windows-wireless-receiver.log
```

Open **Manual connection** and paste the Mac's address and port under **Host address**. Select the trusted label **mac**, leave 1280×720 at 60 Hz, and click **Extend**. The command-line equivalent is:

```powershell
.\display-desktop.exe --receive 192.168.1.20:45820 mac extend 1280 720 60 2> .\windows-wireless-receiver.log
```

Start the Mac host with `mirror` and select **Mirror** in the receiver for the separate mirror check.

To stop the Mac host after the session, identify the exact `display-desktop --host` process and send it a normal termination signal. A disconnected receiver can reconnect to the same running host. Verify display removal on both normal close and link interruption before trying sleep/wake.

## Measurements

The host log records capture and encode FPS, drops, native and one-slot send queue depth, QUIC RTT, changes in sampled RTT, congestion window, and sender-side packet loss counts. The receiver logs payload bitrate, decode FPS, DXGI submission FPS, decode turnaround, render submission time, replaced decoded frames, and RTT. The five-second RTT change describes smoothed RTT variation between reports. It does not measure network packet jitter. The Windows window status exposes FPS, payload bitrate and RTT.

On Windows, use Task Manager to observe the app's CPU, working set and GPU engine. During video playback record the **Video Decode** and **Video Processing** engine readings where available. On macOS, record process CPU and RSS and use Metal System Trace when measuring the renderer. Report each endpoint separately. Available path throughput needs a separate, controlled LAN capacity test. Streaming payload bitrate alone measures application demand. For end-to-end display latency, use a shared visual clock or external high-speed recording. The host and receiver monotonic clocks have independent origins.

After the baseline, leave the session running for ten minutes and repeat at 1080p. Try a brief Wi-Fi disconnect on one endpoint, restore it, and note whether the session reconnects and each virtual display is removed. Record whether multicast and manual IP behave differently. The media path uses bounded reliable QUIC with a per-write deadline and keyframe recovery after sender queue pressure. Adaptive bitrate and a two-device impairment run remain open.
