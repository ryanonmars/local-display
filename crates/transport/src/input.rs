//! A host-initiated bidi stream, independent of receiver-initiated control,
//! video, cursor and decode receipts. QUIC orders movements with button
//! edges. Only adjacent, unsent movements may replace each other.
use super::PeerConnection;
use display_protocol::input::{Event, Grant, Packet};
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, oneshot, watch},
    time::{MissedTickBehavior, interval, timeout},
};

const CAPACITY: usize = 32;
const RENEW: Duration = Duration::from_millis(100);
const EXPIRY: Duration = Duration::from_millis(450);
const MAX_QUEUE_AGE: Duration = Duration::from_millis(150);

#[derive(Default)]
struct Queue {
    id: u64,
    entries: VecDeque<(Instant, Event)>,
}

impl Queue {
    fn push(&mut self, id: u64, event: Event, now: Instant) {
        if id == 0 || self.id != id {
            return;
        }
        if let Some((_, prev)) = self.entries.back_mut()
            && let Some(combined) = prev.coalesce(event)
        {
            *prev = combined;
            return;
        }
        if event == Event::Reset || self.entries.len() >= CAPACITY {
            // Overflow is cancellation. Never lose an up and keep its down.
            self.entries.clear();
            self.entries.push_back((now, Event::Reset));
        } else {
            self.entries.push_back((now, event));
        }
    }

    fn pop(&mut self) -> Option<(Instant, Event)> {
        let (at, event) = self.entries.pop_front()?;
        if at.elapsed() > MAX_QUEUE_AGE {
            self.entries.clear();
            return Some((Instant::now(), Event::Reset));
        }
        Some((at, event))
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Notify,
    timing: Mutex<Timing>,
}

/// Aggregate queue and QUIC handoff times only. No event payloads or
/// timestamps are retained once a record has been written.
#[derive(Default)]
pub struct Timing {
    pub samples: u64,
    pub total: Duration,
    pub maximum: Duration,
}

/// The UI writes to this mailbox directly. No decoder task or JSON command
/// queue participates in pointer delivery.
#[derive(Clone, Default)]
pub struct Source(Arc<Shared>);
impl Source {
    pub fn submit(&self, id: u64, event: Event) {
        self.0.queue.lock().unwrap().push(id, event, Instant::now());
        self.0.ready.notify_one();
    }
    pub fn take_timing(&self) -> Timing {
        std::mem::take(&mut *self.0.timing.lock().unwrap())
    }
    fn activate(&self, id: u64) {
        let mut q = self.0.queue.lock().unwrap();
        if q.id != id {
            q.entries.clear();
            q.id = id;
            self.take_timing();
        }
    }
    async fn next(&self) -> (Instant, Event) {
        loop {
            if let Some(value) = self.0.queue.lock().unwrap().pop() {
                return value;
            }
            self.0.ready.notified().await;
        }
    }
}

/// A blocking decoder or native post must not block the other direction.
/// Joining this guard also makes cleanup precede display lease removal.
pub struct Worker {
    cancel: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Worker {
    fn start<F: Future<Output = ()> + 'static>(
        peer: &PeerConnection,
        run: impl FnOnce(quinn::Connection) -> F + Send + 'static,
    ) -> Option<Self> {
        if !peer.supports_input() {
            return None;
        }
        let connection = peer.0.clone();
        let (cancel, done) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("display-input".into())
            .spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    runtime.block_on(async {
                        tokio::select! {
                            biased;
                            _ = done => {},
                            _ = connection.closed() => {},
                            _ = run(connection.clone()) => {},
                        }
                    });
                }
            })
            .ok()?;
        Some(Self {
            cancel: Some(cancel),
            thread: Some(thread),
        })
    }

    pub fn receiver(
        peer: &PeerConnection,
        source: Source,
    ) -> Option<(Self, watch::Receiver<Grant>)> {
        let (status, updates) = watch::channel(Grant::OFF);
        let worker = Self::start(peer, move |conn| async move {
            struct Clear(Source);
            impl Drop for Clear {
                fn drop(&mut self) {
                    self.0.activate(0);
                }
            }
            let source = Clear(source);
            let _ = send(conn, &source.0, status).await;
        })?;
        Some((worker, updates))
    }

    /// Construct native resources on their owning thread, after negotiation.
    pub fn host<T: Target>(
        peer: &PeerConnection,
        authorization: watch::Receiver<bool>,
        make: impl FnOnce() -> T + Send + 'static,
    ) -> Option<Self> {
        Self::start(peer, move |conn| async move {
            struct Guard<T: Target>(T);
            impl<T: Target> Drop for Guard<T> {
                fn drop(&mut self) {
                    self.0.release();
                }
            }
            let mut target = Guard(make());
            let _ = receive(conn, &mut target.0, authorization).await;
        })
    }
}

pub trait Target {
    /// None if current trust, permission or target display is unavailable.
    fn content(&self) -> Option<[f32; 4]>;
    fn apply(&mut self, event: Event) -> bool;
    fn release(&mut self);
}

// Cancel either side on a partial record. A stopped input channel never
// terminates or renegotiates the display session.
async fn send(
    conn: quinn::Connection,
    source: &Source,
    status: watch::Sender<Grant>,
) -> Option<()> {
    let (mut out, mut input) = conn.accept_bi().await.ok()?;
    out.set_priority(10).ok()?;
    let mut grant = Grant::OFF;
    let mut stamp = 0;
    let mut sequence = 0_u64;
    let mut deadline = tokio::time::Instant::now() + EXPIRY;
    let mut bytes = [0; 32];
    let mut offset = 0;
    loop {
        let sample = tokio::select! {
            biased;
            _=tokio::time::sleep_until(deadline), if grant.id!=0 => {
                grant=Grant::OFF;
                source.activate(0);
                status.send_replace(grant);
                continue
            }
            // read() is cancellation safe. Retain the prefix across UI events.
            value=input.read(&mut bytes[offset..])=>{
                offset+=value.ok()??;
                if offset<bytes.len(){continue}
                offset=0;
                let (next,tick)=Grant::decode(bytes)?;
                if next!=grant {
                    sequence=0;
                    grant=next;
                    source.activate(grant.id);
                    status.send_replace(grant);
                }
                if grant.id==0 {continue}
                deadline=tokio::time::Instant::now()+EXPIRY;
                stamp=tick;
                None
            }
            sample=source.next(), if grant.id!=0 => Some(sample),
        };
        sequence = sequence.checked_add(1)?;
        let packet = Packet {
            id: grant.id,
            stamp,
            sequence,
            event: sample.map(|(_, event)| event),
        };
        timeout(MAX_QUEUE_AGE, out.write_all(&packet.encode()))
            .await
            .ok()?
            .ok()?;
        if let Some((at, _)) = sample {
            let elapsed = at.elapsed();
            let mut timing = source.0.timing.lock().unwrap();
            timing.samples += 1;
            timing.total += elapsed;
            timing.maximum = timing.maximum.max(elapsed);
        }
    }
}

struct Session {
    grant: Grant,
    next_id: u64,
    last: Instant,
    sequence: u64,
    held: Option<(bool, u8)>,
}

impl Session {
    fn update(
        &mut self,
        content: Option<[f32; 4]>,
        target: &mut impl Target,
        now: Instant,
    ) -> bool {
        let expired = now.duration_since(self.last) >= EXPIRY;
        if (self.grant.id != 0).then_some(self.grant.rect) == content
            && (!expired || content.is_none())
        {
            return false;
        }
        target.release();
        self.held = None;
        self.sequence = 0;
        self.last = now;
        self.grant = match content {
            None => Grant::OFF,
            Some(rect) => {
                self.next_id = self.next_id.wrapping_add(1).max(1);
                Grant {
                    id: self.next_id,
                    rect,
                }
            }
        };
        true
    }

    fn admit(&mut self, packet: Packet, now: Instant, clock: u64) -> bool {
        if self.grant.id == 0
            || packet.id != self.grant.id
            || packet.stamp > clock
            || clock - packet.stamp >= EXPIRY.as_millis() as u64
            || now.duration_since(self.last) >= EXPIRY
            || self.sequence.checked_add(1) != Some(packet.sequence)
        {
            return false;
        }
        match packet.event {
            Some(Event::Button {
                right,
                down,
                clicks,
                ..
            }) => {
                let button = Some((right, clicks));
                if self.held != if down { None } else { button } {
                    return false;
                }
                self.held = if down { button } else { None };
            }
            Some(Event::Scroll { .. }) if self.held.is_some() => return false,
            Some(Event::Reset) => self.held = None,
            _ => {}
        }
        self.last = now;
        self.sequence = packet.sequence;
        true
    }
}

async fn receive(
    conn: quinn::Connection,
    target: &mut impl Target,
    mut enabled: watch::Receiver<bool>,
) -> Option<()> {
    let mut seed = [0; 8];
    conn.export_keying_material(&mut seed, b"local-display/input1", b"grant")
        .ok()?;
    let (mut out, mut input) = conn.open_bi().await.ok()?;
    out.set_priority(10).ok()?;
    let start = Instant::now();
    let mut session = Session {
        grant: Grant::OFF,
        next_id: u64::from_be_bytes(seed),
        last: start,
        sequence: 0,
        held: None,
    };
    let mut ticks = interval(RENEW);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut bytes = [0; 35];
    let mut offset = 0;
    let mut budget = 64_f64;
    let mut previous = start;
    loop {
        tokio::select! {
            biased;
            changed=enabled.changed()=>{changed.ok()?;}
            _=ticks.tick()=>{}
            result=input.read(&mut bytes[offset..])=>{
                offset+=result.ok()??;
                if offset<bytes.len(){continue}
                offset=0;
                let now=Instant::now();
                // Allow a short burst, including after a scheduling delay.
                budget=(budget+now.duration_since(previous).as_secs_f64()*360.).min(64.)-1.;
                previous=now;
                if budget<0. {return None}
                let packet=Packet::decode(bytes)?;
                if !*enabled.borrow() || enabled.has_changed().is_err() || packet.id!=session.grant.id {continue}
                if session.admit(packet,now,start.elapsed().as_millis() as u64)
                    && packet.event.is_none_or(|event|target.apply(event)) {continue}
                // An expired batch or invalid transition cannot resume a drag.
                session.update(None,target,now);
            }
        }
        let content = if *enabled.borrow() {
            target.content()
        } else {
            None
        };
        let changed = session.update(content, target, Instant::now());
        if changed || session.grant.id != 0 {
            let bytes = session.grant.encode(start.elapsed().as_millis() as u64);
            timeout(RENEW, out.write_all(&bytes)).await.ok()?.ok()?;
        }
    }
}

#[cfg(test)]
mod tests;
