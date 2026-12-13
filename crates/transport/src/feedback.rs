//! Optional, authenticated decoder feedback on the reverse unidirectional stream.
//! One fixed-size record per complete access unit in reliable stream order.
//! Positions are session-local ordinals, not capture timestamps (a repair can
//! replay the same capture). No shared clock or presentation assumption.
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Decoded,
    RequestSync,
    WaitingForSync,
}

const BAD_RECEIPT: &str = "invalid decoder receipt";

/// A single reader/writer owns the sequence for the entire media session.
/// A partial write or read is fatal. Never retry at a new frame boundary.
#[derive(Default)]
pub struct Sequence(u64);

impl Sequence {
    pub fn ordinal(&self) -> u64 {
        self.0
    }

    fn next(&mut self) -> io::Result<u64> {
        self.0 = self.0.checked_add(1).ok_or_else(invalid)?;
        Ok(self.0)
    }

    pub async fn write(
        &mut self,
        stream: &mut quinn::SendStream,
        outcome: Outcome,
    ) -> io::Result<()> {
        let mut buf = [0; 9];
        buf[..8].copy_from_slice(&self.next()?.to_be_bytes());
        buf[8] = match outcome {
            Outcome::Decoded => 0,
            Outcome::RequestSync => 1,
            Outcome::WaitingForSync => 2,
        };
        stream.write_all(&buf).await.map_err(Into::into)
    }

    pub async fn read(&mut self, stream: &mut quinn::RecvStream) -> io::Result<Outcome> {
        let mut buf = [0; 9];
        stream.read_exact(&mut buf).await.map_err(|_| invalid())?;
        self.parse(buf)
    }

    fn parse(&mut self, buf: [u8; 9]) -> io::Result<Outcome> {
        if buf[..8] != self.next()?.to_be_bytes() {
            return Err(invalid());
        }
        match buf[8] {
            0 => Ok(Outcome::Decoded),
            1 => Ok(Outcome::RequestSync),
            2 => Ok(Outcome::WaitingForSync),
            _ => Err(invalid()),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, BAD_RECEIPT)
}

/// Only for sinks with synchronous one-picture-per-access-unit semantics.
/// Renderer replacement, delayed asynchronous output and network jitter are
/// not decoder loss. Do not send dependent pictures to a cold decoder.
#[derive(Clone, Default)]
pub struct ReferenceChain {
    ready: bool,
    failures: u8,
}

impl ReferenceChain {
    pub fn admit(&self, sync: bool) -> bool {
        self.ready || sync
    }

    /// None means the frame was withheld while waiting for a sync sample.
    pub fn finish(&mut self, produced: Option<bool>) -> io::Result<Outcome> {
        match produced {
            Some(true) => {
                self.ready = true;
                self.failures = 0;
                Ok(Outcome::Decoded)
            }
            None if self.failures > 0 => Ok(Outcome::WaitingForSync),
            _ if self.failures < 2 => {
                self.ready = false;
                self.failures += 1;
                Ok(Outcome::RequestSync)
            }
            _ => Err(io::Error::other(
                "no decoded picture after reference recovery",
            )),
        }
    }
}

/// Sender-side mirror of the negotiated synchronous decoder. Sequence checks
/// wire order. This guard also checks the outcome against the sent picture.
#[derive(Default)]
pub struct ReceiptGuard(ReferenceChain);

impl ReceiptGuard {
    /// Call once per ordered receipt, before returning the picture's credit.
    pub fn observe(&mut self, sync: bool, outcome: Outcome) -> io::Result<()> {
        let mut next = self.0.clone();
        let produced = next.admit(sync).then_some(outcome == Outcome::Decoded);
        if next.finish(produced)? != outcome {
            return Err(invalid());
        }
        self.0 = next;
        Ok(())
    }

    /// True at startup and throughout a repair, until a decoded sync picture.
    pub fn awaiting_sync(&self) -> bool {
        !self.0.ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_picture_requests_once_and_only_sync_restores_decoding() {
        let mut state = ReferenceChain::default();
        assert!(!state.admit(false));
        assert!(state.admit(true));
        assert_eq!(state.finish(Some(true)).unwrap(), Outcome::Decoded);
        assert!(state.admit(false));
        assert_eq!(state.finish(Some(false)).unwrap(), Outcome::RequestSync);
        for _ in 0..10 {
            assert!(!state.admit(false));
            assert_eq!(state.finish(None).unwrap(), Outcome::WaitingForSync);
        }
        assert!(state.admit(true));
        assert_eq!(state.finish(Some(true)).unwrap(), Outcome::Decoded);
        assert!(state.admit(false));
    }

    #[test]
    fn repeated_failed_sync_is_bounded() {
        let mut state = ReferenceChain::default();
        assert_eq!(state.finish(None).unwrap(), Outcome::RequestSync);
        assert_eq!(state.finish(Some(false)).unwrap(), Outcome::RequestSync);
        assert!(state.finish(Some(false)).is_err());
    }

    #[test]
    fn cold_deltas_request_once_and_cannot_restore_sync() {
        let mut guard = ReceiptGuard::default();
        assert!(guard.awaiting_sync());
        assert!(guard.observe(false, Outcome::Decoded).is_err());
        assert!(guard.observe(false, Outcome::WaitingForSync).is_err());
        guard.observe(false, Outcome::RequestSync).unwrap();
        for _ in 0..3 {
            guard.observe(false, Outcome::WaitingForSync).unwrap();
        }
        assert!(guard.observe(false, Outcome::RequestSync).is_err());
        assert!(guard.observe(false, Outcome::Decoded).is_err());
        assert!(guard.awaiting_sync());
        guard.observe(true, Outcome::Decoded).unwrap();
        assert!(!guard.awaiting_sync());
    }

    #[test]
    fn sender_rejects_withheld_sync_and_unbounded_retries() {
        let mut guard = ReceiptGuard::default();
        assert!(guard.observe(true, Outcome::WaitingForSync).is_err());
        guard.observe(true, Outcome::RequestSync).unwrap();
        assert!(guard.observe(true, Outcome::WaitingForSync).is_err());
        guard.observe(true, Outcome::RequestSync).unwrap();
        guard.observe(false, Outcome::WaitingForSync).unwrap();
        assert!(guard.observe(true, Outcome::RequestSync).is_err());
        assert!(guard.awaiting_sync());
    }

    #[test]
    fn successful_repair_restores_sender_retry_budget() {
        let mut guard = ReceiptGuard::default();
        guard.observe(true, Outcome::Decoded).unwrap();
        for _ in 0..3 {
            guard.observe(false, Outcome::Decoded).unwrap();
            assert!(guard.observe(false, Outcome::WaitingForSync).is_err());
            guard.observe(false, Outcome::RequestSync).unwrap();
            guard.observe(false, Outcome::WaitingForSync).unwrap();
            guard.observe(true, Outcome::RequestSync).unwrap();
            assert!(guard.awaiting_sync());
            guard.observe(true, Outcome::Decoded).unwrap();
            assert!(!guard.awaiting_sync());
        }
    }

    #[test]
    fn reversed_replayed_or_unknown_receipts_fail_closed() {
        let mut seq = Sequence::default();
        let mut buf = [0; 9];
        buf[7] = 1;
        buf[8] = 1;
        assert_eq!(seq.parse(buf).unwrap(), Outcome::RequestSync);
        assert!(seq.parse(buf).is_err());
        buf[7] = 2;
        assert!(Sequence::default().parse(buf).is_err());
        buf[7] = 1;
        buf[8] = 3;
        assert!(Sequence::default().parse(buf).is_err());
    }
}
