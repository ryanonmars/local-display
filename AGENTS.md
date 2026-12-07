# Local Display

Local Display is the temporary name of a native, offline extended-display application. Use Rust for the shared engine and GPUI for the desktop controls. Keep the virtual-display, capture, codec, and renderer boundaries platform-specific. Document operating-system and hardware evidence in the compatibility matrix.

- Keep the control plane independent of GPUI, media frameworks, and virtual-display drivers.
- Keep native private API calls inside the macOS adapter. Test true extended topology and removal with OS display enumeration.
- Require explicit pairing before trusting a peer. Treat discovery and IP addresses as routing hints. Never log private keys or screen content.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked`. Record native probe commands and outcomes separately from automated tests.
- Keep research, local documentation, and proprietary artifacts out of commits. Local commits are allowed. Publishing and history changes require approval.
- Keep macOS system security and Windows driver signature enforcement enabled. Privileged driver installation requires authorization.

See `docs/STATUS.md`, `docs/ARCHITECTURE.md`, and `docs/BUILDING.md` for the local handoff.
