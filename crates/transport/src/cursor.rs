//! Cursor v1 is available only after pinned TLS ALPN negotiation. Shapes use
//! the second host uni stream. Hotspot locations use disposable QUIC datagrams.
use crate::PeerConnection;
use std::{io, time::Duration};
use tokio::time::Instant;

const POSITION_BYTES: usize = 17;
pub const MAX_SIDE: u16 = 128;
pub const HEARTBEAT: Duration = Duration::from_millis(75);
const LEASE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub sequence: u64,
    pub revision: u32,
    pub visible: bool,
    /// Top-left-origin fractions of the captured logical display (0..=65535).
    pub x: u16,
    pub y: u16,
}

impl Position {
    fn encode(self) -> [u8; POSITION_BYTES] {
        let mut b = [0; POSITION_BYTES];
        b[..8].copy_from_slice(&self.sequence.to_be_bytes());
        b[8..12].copy_from_slice(&self.revision.to_be_bytes());
        b[12] = u8::from(self.visible);
        b[13..15].copy_from_slice(&self.x.to_be_bytes());
        b[15..].copy_from_slice(&self.y.to_be_bytes());
        b
    }

    fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != POSITION_BYTES || b[12] > 1 {
            return None;
        }
        let p = Self {
            sequence: u64::from_be_bytes(b[..8].try_into().ok()?),
            revision: u32::from_be_bytes(b[8..12].try_into().ok()?),
            visible: b[12] == 1,
            x: u16::from_be_bytes(b[13..15].try_into().ok()?),
            y: u16::from_be_bytes(b[15..].try_into().ok()?),
        };
        (p.sequence > 0 && (!p.visible || p.revision > 0)).then_some(p)
    }
}

#[derive(Debug, PartialEq)]
pub struct Shape {
    pub revision: u32,
    pub width: u16,
    pub height: u16,
    /// Logical width, height, and top-left hotspot offsets, in display fractions.
    pub geometry: [f32; 4],
    pub rgba: Vec<u8>,
}

impl Shape {
    pub fn valid(&self) -> bool {
        let [w, h, x, y] = self.geometry;
        self.revision > 0
            && (1..=MAX_SIDE).contains(&self.width)
            && (1..=MAX_SIDE).contains(&self.height)
            && self.rgba.len() == usize::from(self.width) * usize::from(self.height) * 4
            && w > 0.
            && w <= 1.
            && h > 0.
            && h <= 1.
            && (0.0..=w).contains(&x)
            && (0.0..=h).contains(&y)
    }
}

pub enum Event {
    Shape(Shape),
    Position(Position),
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid cursor record")
}

pub fn send_position(peer: &PeerConnection, p: Position) -> io::Result<()> {
    peer.0
        .send_datagram(p.encode().to_vec().into())
        .map_err(io::Error::other)
}

pub async fn write_shape(out: &mut quinn::SendStream, s: &Shape) -> io::Result<()> {
    if !s.valid() {
        return Err(invalid());
    }
    let mut header = Vec::with_capacity(24);
    header.extend(s.revision.to_be_bytes());
    header.extend(s.width.to_be_bytes());
    header.extend(s.height.to_be_bytes());
    for value in s.geometry {
        header.extend(value.to_be_bytes());
    }
    out.write_all(&header).await?;
    out.write_all(&s.rgba).await?;
    Ok(())
}

async fn read_shape(input: &mut quinn::RecvStream) -> io::Result<Shape> {
    let mut h = [0; 24];
    input.read_exact(&mut h).await.map_err(io::Error::other)?;
    let revision = u32::from_be_bytes(h[0..4].try_into().unwrap());
    let width = u16::from_be_bytes(h[4..6].try_into().unwrap());
    let height = u16::from_be_bytes(h[6..8].try_into().unwrap());
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(invalid());
    }
    let geometry =
        std::array::from_fn(|i| f32::from_be_bytes(h[8 + i * 4..12 + i * 4].try_into().unwrap()));
    let mut shape = Shape {
        revision,
        width,
        height,
        geometry,
        rgba: vec![0; usize::from(width) * usize::from(height) * 4],
    };
    if !shape.valid() {
        return Err(invalid());
    }
    input
        .read_exact(&mut shape.rgba)
        .await
        .map_err(io::Error::other)?;
    Ok(shape)
}

async fn wait_for_expiry(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

pub async fn receive(peer: &PeerConnection, mut notify: impl FnMut(Event)) -> io::Result<()> {
    let mut input = peer.0.accept_uni().await.map_err(io::Error::other)?;
    let mut revision = 0;
    let mut newest = Position::default();
    let mut expiry = None;
    loop {
        let next_shape = read_shape(&mut input);
        tokio::pin!(next_shape);
        loop {
            tokio::select! {
                value = &mut next_shape => {
                    let shape = value?;
                    if shape.revision <= revision {
                        return Err(invalid());
                    }
                    revision = shape.revision;
                    notify(Event::Shape(shape));
                    if newest.revision == revision && expiry.is_some_and(|deadline| Instant::now() < deadline) {
                        notify(Event::Position(newest));
                    }
                    break;
                }
                value = peer.0.read_datagram() => {
                    let p = Position::decode(&value.map_err(io::Error::other)?).ok_or_else(invalid)?;
                    if p.sequence > newest.sequence {
                        newest = p;
                        expiry = p.visible.then(|| Instant::now() + LEASE);
                        notify(Event::Position(Position { visible: p.visible && p.revision == revision, ..p }));
                    }
                }
                _ = wait_for_expiry(expiry) => {
                    expiry = None;
                    notify(Event::Position(Position {visible: false, ..newest}));
                }
            }
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn position_is_fixed_size_and_rejects_invalid_state() {
        let p = Position {
            sequence: 9,
            revision: 1,
            visible: true,
            x: 65535,
            y: 4097,
        };
        assert_eq!(Position::decode(&p.encode()), Some(p));
        let mut b = p.encode();
        b[12] = 2;
        assert!(Position::decode(&b).is_none());
        assert!(Position::decode(&b[..16]).is_none());
    }
}
