//! Pointer v1. All fields are fixed width and big endian. Coordinates are
//! normalized within the complete encoded image, deltas are logical units.
//! A host-issued lease is scoped to one authenticated connection and grant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    Current,
    Absolute { x: f32, y: f32 },
    Relative { x: f32, y: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Reset,
    Move(Position),
    Button {
        position: Position,
        right: bool,
        down: bool,
        clicks: u8,
    },
    Scroll {
        x: f32,
        y: f32,
    },
}

fn delta(x: f32, y: f32) -> bool {
    x.abs() <= 4096.0 && y.abs() <= 4096.0
}

impl Event {
    /// Shared wire and foreign-function validation. No unknown flags, NaNs
    /// or unused payloads are accepted.
    pub fn parse(kind: u8, position: u8, x: f32, y: f32, clicks: u8) -> Option<Self> {
        match (kind, position, clicks) {
            (0, 0, 0) if x == 0.0 && y == 0.0 => return Some(Self::Reset),
            (6, 0, 0) if delta(x, y) => return Some(Self::Scroll { x, y }),
            _ => {}
        }
        let position = match position {
            0 if x == 0.0 && y == 0.0 => Position::Current,
            1 if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
                Position::Absolute { x, y }
            }
            2 if delta(x, y) => Position::Relative { x, y },
            _ => return None,
        };
        match kind {
            1 if clicks == 0 && position != Position::Current => Some(Self::Move(position)),
            2..=5
                if (1..=2).contains(&clicks) && !matches!(position, Position::Relative { .. }) =>
            {
                Some(Self::Button {
                    position,
                    right: kind >= 4,
                    down: kind.is_multiple_of(2),
                    clicks,
                })
            }
            _ => None,
        }
    }

    fn fields(self) -> (u8, u8, f32, f32, u8) {
        let (kind, p, clicks) = match self {
            Self::Reset => return (0, 0, 0., 0., 0),
            Self::Scroll { x, y } => return (6, 0, x, y, 0),
            Self::Move(p) => (1, p, 0),
            Self::Button {
                position,
                right,
                down,
                clicks,
            } => (2 + 2 * u8::from(right) + u8::from(!down), position, clicks),
        };
        match p {
            Position::Current => (kind, 0, 0., 0., clicks),
            Position::Absolute { x, y } => (kind, 1, x, y, clicks),
            Position::Relative { x, y } => (kind, 2, x, y, clicks),
        }
    }

    /// Never combine across a button edge or scroll anchor.
    pub fn coalesce(self, next: Self) -> Option<Self> {
        use Position::*;
        match (self, next) {
            (Self::Move(Absolute { .. }), Self::Move(Absolute { .. })) => Some(next),
            (Self::Move(Relative { x, y }), Self::Move(Relative { x: a, y: b })) => {
                Self::parse(1, 2, x + a, y + b, 0)
            }
            (Self::Scroll { x, y }, Self::Scroll { x: a, y: b }) => {
                Self::parse(6, 0, x + a, y + b, 0)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grant {
    pub id: u64,
    pub rect: [f32; 4],
}

impl Grant {
    pub const OFF: Self = Self {
        id: 0,
        rect: [0.; 4],
    };

    pub fn encode(self, stamp: u64) -> [u8; 32] {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&self.id.to_be_bytes());
        bytes[8..16].copy_from_slice(&stamp.to_be_bytes());
        for (chunk, value) in bytes[16..].as_chunks_mut::<4>().0.iter_mut().zip(self.rect) {
            chunk.copy_from_slice(&value.to_be_bytes());
        }
        bytes
    }

    pub fn decode(bytes: [u8; 32]) -> Option<(Self, u64)> {
        let id = u64::from_be_bytes(bytes[..8].try_into().ok()?);
        let stamp = u64::from_be_bytes(bytes[8..16].try_into().ok()?);
        let mut rect = [0.; 4];
        for (value, chunk) in rect.iter_mut().zip(bytes[16..].as_chunks::<4>().0) {
            *value = f32::from_be_bytes(*chunk);
        }
        let [x, y, w, h] = rect;
        let grant = Self { id, rect };
        (grant == Self::OFF
            || (id != 0
                && x >= 0.
                && y >= 0.
                && w > 0.
                && h > 0.
                && x + w <= 1.000001
                && y + h <= 1.000001))
            .then_some((grant, stamp))
    }
}

/// Stamp echoes host monotonic time. No cross-device clock comparison.
/// An empty event is a lease response, including while holding still.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packet {
    pub id: u64,
    pub stamp: u64,
    pub sequence: u64,
    pub event: Option<Event>,
}

impl Packet {
    pub fn encode(self) -> [u8; 35] {
        let mut bytes = [0; 35];
        bytes[..8].copy_from_slice(&self.id.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.stamp.to_be_bytes());
        bytes[16..24].copy_from_slice(&self.sequence.to_be_bytes());
        let (kind, p, x, y, n) = self.event.map_or((7, 0, 0., 0., 0), Event::fields);
        bytes[24..27].copy_from_slice(&[kind, p, n]);
        bytes[27..31].copy_from_slice(&x.to_be_bytes());
        bytes[31..].copy_from_slice(&y.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: [u8; 35]) -> Option<Self> {
        let id = u64::from_be_bytes(bytes[..8].try_into().ok()?);
        let stamp = u64::from_be_bytes(bytes[8..16].try_into().ok()?);
        let sequence = u64::from_be_bytes(bytes[16..24].try_into().ok()?);
        let x = f32::from_be_bytes(bytes[27..31].try_into().ok()?);
        let y = f32::from_be_bytes(bytes[31..].try_into().ok()?);
        let event = if bytes[24] == 7 && bytes[25..] == [0; 10] {
            None
        } else {
            Some(Event::parse(bytes[24], bytes[25], x, y, bytes[26])?)
        };
        (id != 0 && sequence != 0).then_some(Self {
            id,
            stamp,
            sequence,
            event,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_records_are_strict_and_round_trip() {
        let grant = Grant {
            id: 51,
            rect: [0., 0.1, 1., 0.8],
        };
        assert_eq!(Grant::decode(grant.encode(4)), Some((grant, 4)));
        assert!(
            Grant::decode(
                Grant {
                    id: 1,
                    rect: [0., 0., f32::NAN, 1.]
                }
                .encode(1)
            )
            .is_none()
        );
        for event in [
            None,
            Some(Event::Reset),
            Some(Event::Move(Position::Relative { x: -2., y: 1. })),
            Some(Event::Button {
                position: Position::Absolute { x: 0., y: 1. },
                right: false,
                down: true,
                clicks: 2,
            }),
            Some(Event::Scroll { x: -5., y: 3. }),
        ] {
            let packet = Packet {
                id: 1,
                stamp: 78,
                sequence: 3,
                event,
            };
            let mut bytes = packet.encode();
            assert_eq!(Packet::decode(bytes), Some(packet));
            bytes[24] = 255;
            assert!(Packet::decode(bytes).is_none());
        }
        for invalid in [f32::NAN, f32::INFINITY, -0.01, 1.1] {
            assert!(Event::parse(1, 1, invalid, 0.5, 0).is_none());
        }
        assert!(Event::parse(6, 0, 5000., 1., 0).is_none());
        assert!(Event::parse(2, 1, 0., 0., 3).is_none());
    }
}
