# Security

## Device identity and trust

macOS stores the installation's private identity in Keychain. Windows stores it in a user-scoped DPAPI-protected record in the local profile. The trust store contains the approved peer's public certificate and its SHA-256 pin. A separate, size-limited local file can hold a nickname and the operating system last reported over authenticated presence. Display metadata may be changed independently of the pin. Existing certificate records retain their original formats.

DNS-SD names, fingerprints, and addresses are untrusted route hints. A separate TLS 1.3 presence exchange mutually verifies the saved peer certificates and reports supported session roles. Only a verified, compatible reply can make a trusted device available. Reinstalling with a new identity requires fresh pairing. Media transport repeats exact mutual certificate checks, with session resumption and early data disabled. Loopback tests use disposable identities on IPv4 loopback.

**My Devices → Forget device** removes all local pin aliases and display metadata for the selected certificate. It also stops any matching GUI session and refreshes presence. Trust is pairwise. To revoke the reciprocal relationship, forget this computer on the peer as well. The diagnostic `--pair forget LABEL` removes that specific label. Stop any separate terminal host or receiver before revoking its pin because a running process can retain the certificate in memory.

## Sessions

The host user explicitly selects a paired peer and authorizes either extend or mirror. The control plane checks that choice before native capture starts. The transport admits only private, link-local, or loopback addresses and disables active QUIC migration. Private addressing is a routing constraint. It does not establish peer identity or guarantee a physical network topology.

The control codec caps messages at 4096 bytes before reading the payload. The video codec caps access units at 8 MiB and bounds NAL counts and decoder dimensions. QUIC enforces stream counts, flow-control windows, and pre-authentication limits. Capture, encoded handoff, and rendering use bounded queues. A partially read or written media frame times out and ends the session. More resource-abuse and lossy-network testing is required.

Logs stay local and cover session state and performance. The developer app does not save screen contents, and logs omit private keys and pairing material. No external analytics, upload or authentication service is configured.

## Interactive pairing

Open **Add Device** on both computers to advertise and listen for pairing requests. The pairing window closes its listener on dismissal, completion or expiry. The terminal diagnostic commands exchange public certificates and require comparison of the complete SHA-256 fingerprints.

The TCP introduction carries bounded public certificates and device names. An accepted request opens a dedicated QUIC connection with pairing-specific ALPN and exact mutual TLS checks against those candidate certificates. The two endpoints commit to fresh random values before revealing them. The commitments and displayed code bind the TLS exporter, the certificate fingerprints, the device names, and the ordered roles. Separate TLS connections created by a relaying attacker have independent bindings. Committing before revealing limits a split-channel attacker to guessing the eight-digit match for each fresh attempt. [TLS exporter channel binding](https://www.rfc-editor.org/rfc/rfc9266.html) · [Short authentication strings and commitments](https://www.rfc-editor.org/rfc/rfc6189.html#section-4.4.1.1)

The app processes one pairing attempt at a time and admits a new incoming introduction at most once every two seconds. Incoming attempts require local acceptance before code generation. Compare the eight digits directly on both screens. The code expires and both peers must confirm before either can save a pin. The confirmed name travels with the pin and identifies the paired device in session controls. A subsequent display session requires the saved exact pins and separate host consent. Tests cover both confirmations, decline, a tampered introduction, and channel or role changes.


## iOS and iPadOS

The device key is stored in an application-scoped, non-synchronizing Keychain item with When Unlocked, This Device Only accessibility. Confirmed public certificates and nicknames use the shared trust record format in a private app directory excluded from backups. Revocation removes the local pin, refreshes the mutual TLS roots, and stops any stream from that identity. Preferring automatic receipt affects authenticated display offers while the receiver is active. It grants no screen capture permission.

The native system Bonjour browser handles local network consent. Pairing advertisements expose a name and routing hint during the two-minute Add Device window. Trusted presence advertises a port and fingerprint hint after pairing with at least one peer. The protocol separately verifies the presented exact certificate. Backgrounding stops the listener and pending consent, pairing, and video work. Session reports contain numeric measurements and require explicit sharing. [Apple local network privacy](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
