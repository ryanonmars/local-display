# Local Display

Local Display is the temporary name of a native, offline extended-display application. Use Rust for the shared engine and GPUI for the desktop controls. Keep the virtual-display, capture, codec, and renderer boundaries platform-specific. Document operating-system and hardware evidence in the compatibility matrix.

- Keep the control plane independent of GPUI, media frameworks, and virtual-display drivers.
- Keep native private API calls inside the macOS adapter. Test true extended topology and removal with OS display enumeration.
- Require explicit pairing before trusting a peer. Treat discovery and IP addresses as routing hints. Never log private keys or screen content.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked`. Record native probe commands and outcomes separately from automated tests.
- Keep research, local documentation, and proprietary artifacts out of commits. Local commits are allowed. Publishing and history changes require approval.
- Keep macOS system security and Windows driver signature enforcement enabled. Privileged driver installation requires authorization.

See `docs/STATUS.md`, `docs/ARCHITECTURE.md`, and `docs/BUILDING.md` for the local handoff.

## Privacy and browser automation

- Obtain explicit user authorization before any browser automation. Permission to develop, test, or use a service does not by itself authorize browser automation. Prefer official APIs and command-line tools where appropriate.
- Never transmit private project information to an external service without explicit user authorization covering the information and destination. This applies to search queries, URLs, API calls, command-line tools, and uploads.
- Never use clipboard-based browser navigation. Prefer direct navigation to validated URLs. Before submitting any navigation, verify the complete destination, including scheme, hostname, path, query, and fragment, against the intended URL. If using an address field, set it directly and verify its complete value and focus in a separate step before submission.
- Stop browser automation immediately if clipboard contents, field values, focus, or the navigation destination differ from expectations, or if the full destination cannot be verified. Report the discrepancy and wait for user authorization before resuming.
- Preserve incident evidence outside the repository. Never upload the evidence or include its contents in commits, issues, release notes, or other shared artifacts.
