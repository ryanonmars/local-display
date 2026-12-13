use super::{Controller, FULL, PERIOD, SECOND, SLOTS, Sample, stats};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::Path,
};

const PRESSURE: Sample = Sample {
    elapsed_us: 0,
    service_us: 38_000,
    bytes: 50_000,
    encode_us: 12_000,
    sync: false,
    decode_us: Some(4_000),
};

fn trial(mut make: impl FnMut(u64, bool) -> (u64, Sample)) -> Vec<u64> {
    let mut controller = Controller::new(PERIOD, FULL);
    let mut elapsed = 0;
    let mut changes = Vec::new();
    while elapsed < 30 * SECOND {
        let (dt, mut s) = make(elapsed, changes.last().is_some_and(|&b| b < FULL));
        elapsed += dt;
        s.elapsed_us = elapsed;
        if let Some(rate) = controller.observe(s) {
            changes.push(rate);
        }
    }
    changes
}

#[test]
fn rejects_ambiguous_slowdowns() {
    for s in [
        Sample {
            encode_us: 38_000,
            ..PRESSURE
        },
        Sample {
            decode_us: Some(16_000),
            ..PRESSURE
        },
        Sample {
            decode_us: None,
            ..PRESSURE
        },
        Sample {
            bytes: 8_000,
            ..PRESSURE
        },
        Sample {
            service_us: 14_000,
            ..PRESSURE
        },
        Sample {
            sync: true,
            ..PRESSURE
        },
    ] {
        assert!(trial(|_, _| (20_833, s)).is_empty());
    }
    // 100 ms silence every 524 ms even with an otherwise elevated floor.
    assert!(
        trial(|t, _| (
            if t % 524_000 < PERIOD {
                100_000
            } else {
                PERIOD
            },
            PRESSURE
        ))
        .is_empty()
    );
    assert!(trial(|t, _| (if t < 5 * SECOND { 20_833 } else { PERIOD }, PRESSURE)).is_empty());
    assert!(trial(|_, _| (PERIOD, PRESSURE)).is_empty());
}

#[test]
fn restore_on_failed_probe_or_sustained_spare_capacity() {
    let transitions = [FULL * 3 / 4, FULL];
    // No byte or latency relief means rollback without repeated quality changes.
    assert_eq!(trial(|_, _| (20_833, PRESSURE)), transitions);
    let changes = |restore: bool| {
        trial(|t, reduced| {
            if restore && t > 15 * SECOND {
                (
                    PERIOD,
                    Sample {
                        service_us: 14_000,
                        ..PRESSURE
                    },
                )
            } else if reduced {
                (
                    PERIOD,
                    Sample {
                        bytes: 37_500,
                        service_us: 25_000,
                        ..PRESSURE
                    },
                )
            } else {
                (20_833, PRESSURE)
            }
        })
    };
    assert_eq!(changes(false), [transitions[0]]);
    assert_eq!(changes(true), transitions);
}

#[test]
fn slow_decoder_or_missing_telemetry_restores_quality_after_confirmed_relief() {
    for reported in [None, Some(18_000)] {
        let changes = trial(|t, reduced| {
            if t < 10 * SECOND && !reduced {
                return (20_833, PRESSURE);
            }
            let decode_us = if t < 12 * SECOND {
                Some(4000)
            } else {
                reported
            };
            (
                PERIOD,
                Sample {
                    bytes: 37_500,
                    service_us: 25_000,
                    decode_us,
                    ..PRESSURE
                },
            )
        });
        assert_eq!(changes, [FULL * 3 / 4, FULL]);
    }
}

fn fixture_root() -> std::path::PathBuf {
    std::env::var_os("ABR_TRACES")
        .expect("absolute path to local post4 trace directory")
        .into()
}

// Timed service model, not a video stream. Use corresponding measured payload
// sizes from the middle two identical workload loops, without splicing bitstreams.
fn sizes(path: &Path, height: u64, suffix: &str) -> Vec<usize> {
    let data =
        fs::read_to_string(path.join(format!("step-{height}-demand{suffix}/frames.csv"))).unwrap();
    let frames: Vec<_> = data
        .lines()
        .skip(1 + 361)
        .take(722)
        .map(|line| {
            let (_, bytes) = line
                .split_once(",0,")
                .expect("unexpected sync in steady loops");
            bytes.parse().unwrap()
        })
        .collect();
    assert_eq!(frames.len(), 722);
    frames
}

#[test]
#[ignore = "requires measured full and stepped VideoToolbox payload ledgers"]
fn replay_payloads() {
    let root = fixture_root();
    for (width, height, encode_us) in [(2560, 1440, 12_000), (2732, 2048, 18_000)] {
        let bps = width * height * 6;
        let large = sizes(&root, height, "");
        let small = sizes(&root, height, "-step");
        for adaptive in [false, true] {
            let mut abr = Controller::new(PERIOD, bps);
            let mut pending = VecDeque::<Sample>::new();
            let mut events = Vec::new();
            let mut next = 0;
            let mut link_free = 0;
            let mut sink_free = 0;
            let mut target = bps;
            let mut changes = Vec::new();
            loop {
                let now = if pending.len() == SLOTS {
                    next.max(pending[0].elapsed_us)
                } else {
                    next
                };
                if now >= 32 * SECOND {
                    break;
                }
                while pending.front().is_some_and(|s| s.elapsed_us <= now) {
                    let s = pending.pop_front().unwrap();
                    if adaptive && let Some(t) = abr.observe(s) {
                        target = t;
                        changes.push((s.elapsed_us, t));
                    }
                }
                let capture = now / PERIOD * PERIOD;
                next = capture + PERIOD;
                let ledger = if target == bps { &large } else { &small };
                let bytes = ledger[(capture / PERIOD) as usize % ledger.len()];
                let capacity = if now < 20 * SECOND {
                    bps * 85 / 100
                } else {
                    bps * 4
                };
                let write = now + encode_us;
                link_free = link_free.max(write) + (bytes as u64 * 8_000_000).div_ceil(capacity);
                sink_free = sink_free.max(link_free + 6000) + 4000;
                pending.push_back(Sample {
                    elapsed_us: sink_free,
                    service_us: sink_free - write,
                    bytes,
                    encode_us,
                    ..PRESSURE
                });
                events.push((capture, sink_free));
            }
            if adaptive {
                assert_eq!(
                    changes.iter().map(|c| c.1).collect::<Vec<_>>(),
                    [bps * 3 / 4, bps]
                );
            }
            let label = format!("{height} adaptive={adaptive}");
            eprintln!("{label} changes={changes:?}");
            stats(&label, &events, 0, 20);
            stats(&label, &events, 11, 20);
            stats(&label, &events, 21, 32);
        }
    }
}

fn field(line: &str, key: &str) -> u64 {
    line.split_ascii_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
#[ignore = "requires post4 physical host logs, no network access"]
fn replay_physical_controls() {
    for trial in [
        "baseline",
        "movieAB",
        "movieBA",
        "radioAB",
        "radioBA",
        "interaction",
    ] {
        let (height, bps) = if trial == "interaction" {
            (1440, 22_118_400)
        } else {
            (2048, 33_570_816)
        };
        let log =
            fs::read_to_string(fixture_root().join(format!("{trial}/run-0-{height}/host.log")))
                .unwrap();
        let mut frames = HashMap::new();
        let mut abr = Controller::new(PERIOD, bps);
        let mut start = None;
        let mut decode = None;
        let mut latest = 0;
        let mut known = 0;
        let mut count = 0;
        let mut changes = Vec::new();
        for line in log.lines() {
            if line.contains("remote receiver statistics") {
                decode = line
                    .split_once("decode_us: Some(")
                    .and_then(|(_, s)| s.split_once(')'))
                    .and_then(|(n, _)| n.parse().ok())
                    .map(|d| (latest, d));
            } else if line.contains("host pulled encoded frame") {
                frames.insert(field(line, "frame_id="), (field(line, "encode_us="), None));
            } else if line.contains("host wrote media frame") {
                frames.get_mut(&field(line, "frame_id=")).unwrap().1 = Some((
                    field(line, "media_bytes="),
                    field(line, "capture_to_write_start_us="),
                ));
            } else if line.contains("host decoder receipt") {
                let id = field(line, "frame_id=");
                let (encode_us, write) = frames.remove(&id).unwrap();
                let (bytes, offset) = write.unwrap();
                let t = field(line, "receipt_ns=");
                latest = (t - *start.get_or_insert(id)) / 1000;
                let decode_us = decode
                    .filter(|(at, _)| latest - at <= 10 * SECOND)
                    .map(|(_, d)| d);
                known += usize::from(decode_us.is_some());
                count += 1;
                let sample = Sample {
                    elapsed_us: latest,
                    service_us: (t - id) / 1000 - offset,
                    bytes: bytes as usize,
                    encode_us,
                    decode_us,
                    sync: line.contains("sync=true") || !line.contains("outcome=Decoded"),
                };
                if let Some(rate) = abr.observe(sample) {
                    changes.push((latest, rate));
                }
            }
        }
        eprintln!("{trial} receipts={count} with_decode={known} decisions={changes:?}");
        assert!(known > 1000);
        assert!(
            changes.is_empty(),
            "unexpected reduction in negative control"
        );
    }
}
