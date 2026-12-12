//! Only for signed development trials. A slow diagnostic sink must not
//! stall the encoder handoff, or leave a plausible but incomplete trace.
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};
use tracing_subscriber::fmt::MakeWriter;

const MAX_RECORD: usize = 8192;
type Queue = SyncSender<Option<Box<[u8]>>>;

struct Target {
    pulls: AtomicUsize,
    intervene: bool,
}

impl Target {
    fn record(&self, bytes: &[u8]) -> io::Result<()> {
        if self.intervene
            && std::str::from_utf8(bytes).is_ok_and(|s| s.contains("host pulled encoded frame"))
            && self.pulls.fetch_add(1, Relaxed) == 239
        {
            // Reproduce one slow sink outside stderr's own lock in both arms.
            thread::sleep(Duration::from_millis(200));
            eprintln!("trial_trace injected_pull=240");
        }
        io::stderr().write_all(bytes)
    }
}

enum Output {
    Inline(Target),
    Worker(Queue),
}

struct Trace {
    output: Output,
    lost: Arc<AtomicUsize>,
}

impl<'a> MakeWriter<'a> for Trace {
    type Writer = &'a Self;
    fn make_writer(&'a self) -> Self::Writer {
        self
    }
}

impl Write for &Trace {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let ok = match &self.output {
            Output::Inline(target) => target.record(data).is_ok(),
            Output::Worker(tx) => {
                data.len() <= MAX_RECORD && tx.try_send(Some(data.into())).is_ok()
            }
        };
        if !ok {
            // Do not let tracing retry synchronously on the calling thread.
            self.lost.fetch_add(1, Relaxed);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Drain {
    worker: Option<(Queue, thread::JoinHandle<()>)>,
    lost: Arc<AtomicUsize>,
}

impl Drop for Drain {
    fn drop(&mut self) {
        // Drain explicitly before the GPUI event loop exits.
        if let Some((tx, handle)) = self.worker.take() {
            let _ = tx.send(None);
            if handle.join().is_err() {
                self.lost.fetch_add(1, Relaxed);
            }
        }
        eprintln!("trial_trace complete lost={}", self.lost.load(Relaxed));
    }
}

pub(super) fn init() -> Option<Drain> {
    let mode = std::env::var("LOCAL_DISPLAY_TRIAL_TRACE").unwrap_or_default();
    if !matches!(mode.as_str(), "inline" | "worker") {
        crate::desktop::init_tracing(false);
        return None;
    }

    let target = Target {
        pulls: AtomicUsize::new(0),
        intervene: std::env::var("LOCAL_DISPLAY_TRIAL_DELAY_LOG").as_deref() == Ok("1"),
    };
    let lost = Arc::new(AtomicUsize::new(0));
    let mut drain = Drain {
        worker: None,
        lost: lost.clone(),
    };
    let output = if mode == "worker" {
        let (tx, rx) = sync_channel::<Option<Box<[u8]>>>(512);
        let counter = lost.clone();
        let handle = thread::spawn(move || {
            while let Ok(Some(bytes)) = rx.recv() {
                if target.record(&bytes).is_err() {
                    counter.fetch_add(1, Relaxed);
                }
            }
        });
        drain.worker = Some((tx.clone(), handle));
        Output::Worker(tx)
    } else {
        Output::Inline(target)
    };
    tracing_subscriber::fmt()
        .with_env_filter(crate::desktop::tracing_filter())
        .with_ansi(false)
        .with_writer(Trace { output, lost })
        .init();
    eprintln!("trial_trace writer={mode}");
    Some(drain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_or_failed_trace_queue_invalidates_measurement_without_blocking() {
        let (tx, rx) = sync_channel(1);
        let sink = Trace {
            output: Output::Worker(tx),
            lost: Arc::default(),
        };
        let mut writer = sink.make_writer();
        writer.write_all(b"first").unwrap();
        writer.write_all(b"overflow").unwrap();
        assert_eq!(&*rx.recv().unwrap().unwrap(), b"first");
        writer.write_all(&[0; MAX_RECORD + 1]).unwrap();
        drop(rx);
        writer.write_all(b"closed").unwrap();
        assert_eq!(sink.lost.load(Relaxed), 3);
    }
}
