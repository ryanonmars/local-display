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
#[derive(Default)]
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
    fn reversed_replayed_or_unknown_receipts_fail_closed() {
        let mut seq = Sequence::default();
        let mut buf = [0; 9];
        buf[7] = 1;
        assert_eq!(seq.parse(buf).unwrap(), Outcome::Decoded);
        assert!(seq.parse(buf).is_err());
        buf[7] = 2;
        assert!(Sequence::default().parse(buf).is_err());
        buf[7] = 1;
        buf[8] = 3;
        assert!(Sequence::default().parse(buf).is_err());
    }
}
