# Building and running

## macOS

Install full Xcode plus its Metal compiler components and select Xcode as the active developer directory. Rustup loads the Rust 1.100.1 pin from `rust-toolchain.toml`.

```sh
cargo build --workspace --locked
cargo run --locked -p display-desktop
cargo run --locked -p display-desktop -- --smoke-test
cargo run --locked -p display-desktop -- --design-preview
cargo run --locked -p display-desktop -- --video-preview
cargo run --locked -p display-desktop -- --set-name "Office Mac"
cargo run --locked -p display-platform-macos --bin macos-probe -- virtual-display
cargo run --locked -p display-platform-macos --bin macos-probe -- h264 --render
cargo run --locked -p display-platform-macos --bin macos-probe -- capture-access
```

The app discovers trusted devices in the background. Open **Add Device** on both computers to make them visible for pairing. **Settings** saves the device name, appearance and display defaults in the OS per-user configuration directory. [Design preview](UI.md#design-preview) · [Discovery lifecycle](ARCHITECTURE.md#device-availability-and-trusted-devices)

Run the native probes from an active graphical desktop. The virtual-display probe temporarily changes display topology and then restores it. The synthetic codec probe requires VideoToolbox hardware. Real capture requires an OS Screen Recording grant for the capture executable or bundle.

## iPhone and iPad

Build the pinned Rust engine as a two-slice static XCFramework and generate the SwiftUI project with XcodeGen. Sign an ARM64 device build using the existing developer team or select an Apple Silicon simulator. [Verified toolchain and build commands](IOS.md#build-locally)

## Windows x86-64

Install Rustup and Visual Studio Build Tools with the **Desktop development with C++** workload, MSVC x64 tools, C++ CMake tools, and a Windows 11 SDK. The build uses `rc.exe` for the executable manifest and the release build uses `fxc.exe` to generate GPUI shaders. In an **x64 Native Tools Command Prompt**, run these commands from the checkout. [Microsoft Rust development setup](https://learn.microsoft.com/en-us/windows/dev-environment/rust/setup)

```bat
rustup toolchain install 1.100.1-x86_64-pc-windows-msvc --profile minimal --component clippy --component rustfmt
cargo +1.100.1-x86_64-pc-windows-msvc build --workspace --locked --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\debug\windows-probe.exe
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe --smoke-test
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe
```

Use the [Windows receiver guide](testing/windows-receiver.md) for pairing and testing on two computers. Consult [compatibility](COMPATIBILITY.md) for the available build and runtime evidence. Future driver work also requires the WDK and its signing and validation toolchain.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --locked -p display-platform-macos --test native -- --ignored --test-threads=1
cargo run --locked -p display-transport --example control-rtt
```

Native smoke tests are explicit. Cargo test runs shared behavior checks without creating a desktop window or virtual display.

## Reproduce the Windows cross-build from macOS

The initial cross-build used the [LLVM/MinGW 20261202 macOS universal UCRT archive](https://github.com/mstorsjo/llvm-mingw/releases/tag/20261202), SHA-256 `cbf33e0d169989c45f250c01e22f6db85471def1c53474a9b408419de2f2e4fa`. Put its `bin` directory on your PATH, then run:

```sh
rustup target add --toolchain 1.100.1 x86_64-pc-windows-gnullvm
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
cargo build --workspace --locked --target x86_64-pc-windows-gnullvm
```

The driver and runtime must still be checked on Windows. The cross-build uses a different ABI from the intended MSVC production build.

## macOS streaming and pairing

Use `/Applications/Local Display.app` for ordinary sessions after installing the signed direct release. The local build script creates `target/dev/Local Display Dev.app`. Release and development use separate device identities, pairing records, display preferences and logs. Pair the development app separately and grant it Screen Recording or Local Network access when asked. Quit any earlier legacy or benchmark copy before launching the release, since those copies can share the release identity. Current release and development builds may be open together. They take turns hosting using a shared system resource lock and retain the existing media port for compatibility with earlier receivers.

Use a consistent signing identity and bundle path across builds. Set `LOCAL_DISPLAY_CODESIGN_IDENTITY` to the exact name or SHA-1 of a local Apple Development or Developer ID Application signing identity, then build and open the bundle:

```sh
LOCAL_DISPLAY_CODESIGN_IDENTITY="your signing identity" scripts/build-macos-dev-app.sh
open "$PWD/target/dev/Local Display Dev.app"
```

On the Mac, choose **Connect…** beside a trusted display, select **Extend** or **Mirror**, and choose **Start sharing**. If asked, read the explanation and choose **Allow Screen Recording**. Follow the macOS prompt or use **Open System Settings** to enable the running app by name in **Screen & System Audio Recording**. Return to the app and use **Quit & Relaunch** if offered. The app remembers the selected mode and waits for you to resume. The receiver can run without this permission.

To try local streaming, open **Settings → Diagnostics**, then choose **Start test** under **Test on this Mac**. The test uses the saved default display settings. Make sure the signed bundle has Screen Recording access first.

The script also supports ad-hoc development signing. macOS may require a new approval when an ad-hoc build changes. The bundled executable is `target/dev/Local Display Dev.app/Contents/MacOS/display-desktop`. See the [real desktop test](testing/macos-desktop-session.md) for verification and measurement.

For diagnostic terminal pairing, use the executable in the same built bundle for every command.

```sh
bin="$PWD/target/dev/Local Display Dev.app/Contents/MacOS/display-desktop"
"$bin" --pair export ./this-mac.der
"$bin" --pair fingerprint
```

Exchange both public DER files. On each Mac, display the fingerprint directly on the other Mac's own screen or through another independently authenticated channel. On this Mac, run `"$bin" --pair trust other-mac ./other-mac.der` and type the other Mac's full fingerprint. Repeat the reciprocal step on the other Mac. List and revoke stored pins using `--pair list` and `--pair forget LABEL`.

Set `MAC_LAN_IP` to the Mac host’s current LAN IPv4 address in both shells. Run the host with a mode you explicitly permit, for example `"$bin" --host "${MAC_LAN_IP}:5201" other-mac extend`. Launch the receiver with `"$bin" --receive "${MAC_LAN_IP}:5201" host-mac extend 1280 720 60`. Only the host needs Screen Recording permission. If macOS attributes a terminal-launched capture to the terminal instead of the bundle, launch the host using `open -n -a "$PWD/target/dev/Local Display Dev.app" --args --host "${MAC_LAN_IP}:5201" other-mac extend` and the bundle's grant. Use Ctrl-C for a terminal host or stop the standalone host process with SIGTERM. Closing the receiver stops its session. The CLI examples use manual addressing and terminal pairing. The running host also advertises its endpoint by DNS-SD for the receiver to find.
