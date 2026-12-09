# Local Display

Local Display is the working name for a native macOS and Windows application that turns a second computer into an extended monitor over a local connection.

Local Display is wireless-first. Ethernet and other IP-capable wired links use the same transport. Both desktop apps find nearby devices and display a matching code for interactive pairing. The macOS developer bundle provides host-only Screen Recording setup and Extend and Mirror controls. A physical Apple Silicon Mac and Windows 11 PC paired over Wi-Fi and displayed a real 720p/60 extended desktop. Receiver telemetry also verified live 1080p/60 and 1440p/60 sessions. [Test results](docs/testing/test-results.md#physical-mac-to-windows-wi-fi)

The native iPhone and iPad receiver is in development. [iOS build and testing guide](docs/IOS.md)

## Windows 11 x64

Install Git for Windows, [Rustup](https://rustup.rs/), and Visual Studio 2022 Build Tools or newer. In Visual Studio Installer, select **Desktop development with C++**, including the **MSVC x64/x86 build tools** (v143 for Visual Studio 2022), a **Windows 11 SDK**, and **C++ CMake tools for Windows**. The SDK provides `rc.exe` for the GPUI Windows manifest. Cargo builds the pinned GPUI 0.2.2 crate and its dependencies from `Cargo.lock`. [Microsoft Rust setup](https://learn.microsoft.com/en-us/windows/dev-environment/rust/setup)

Open **x64 Native Tools Command Prompt for VS**. Sign into GitHub with the account that has access to the private repository when Git Credential Manager prompts you. Then build and run the receiver.

```bat
git clone https://github.com/ryanonmars/local-display.git
cd local-display
rustup toolchain install 1.100.1-x86_64-pc-windows-msvc --profile minimal --component clippy --component rustfmt
cargo +1.100.1-x86_64-pc-windows-msvc build --workspace --locked --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\debug\windows-probe.exe
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe --smoke-test
.\target\x86_64-pc-windows-msvc\debug\display-desktop.exe
```

Use the GPU vendor driver. Windows 11 N requires the Media Feature Pack and a restart for Media Foundation. Receiving uses Direct3D 11 and Media Foundation hardware H.264 decoding. The WDK and a virtual display driver are needed only for future Windows extended-display hosting. [Media Feature Pack](https://support.microsoft.com/en-au/windows/experience/platform-variants/media-feature-pack-for-windows-n)

The native MSVC build, GPUI smoke test, Media Foundation hardware decoding and Direct3D presentation passed on Windows 11 x64. For graphical pairing and a 720p wireless session from a Mac, follow the [Windows receiver guide](docs/testing/windows-receiver.md).

## macOS

With full Xcode selected and Rustup installed, build and open the development bundle.

```sh
scripts/build-macos-dev-app.sh
open "$PWD/target/dev/Local Display.app"
```

Use [Design Preview](docs/UI.md#design-preview) to try the interface without a second computer.

See the [build guide](docs/BUILDING.md) for consistent development signing and permission setup, the [project status](docs/STATUS.md) for the development handoff, and the [compatibility matrix](docs/COMPATIBILITY.md) for verified results.
