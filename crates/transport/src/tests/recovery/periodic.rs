//! Pause the forward serializer six times, keeping FIFO order, the existing
//! bounded proxy queue and reverse service intact. No deliberate packet loss.
//! This is a delayed-service hypothesis, not a model of the Wi-Fi radio.

use super::*;

const PERIOD: Duration = Duration::from_millis(524);
pub(super) const PAUSE: Duration = Duration::from_millis(90);
const COUNT: u32 = 6;

pub(super) fn span() -> Duration {
    PERIOD * (COUNT - 1) + PAUSE
}

// A datagram straddling a pause resumes with only its unsent bytes left.
// Include packets queued before the pause whose service falls inside it.
pub(super) fn finish(onset: Instant, mut ready: Instant, mut service: Duration) -> Instant {
    for i in 0..COUNT {
        let stop = onset + PERIOD * i;
        if ready + service <= stop {
            break;
        }
        if ready < stop + PAUSE {
            service -= stop.saturating_duration_since(ready);
            ready = stop + PAUSE;
        }
    }
    ready + service
}

// Measure from service reopening, including the unchanged 8 ms propagation
// time. Do not let the next period rescue a missed recovery.
pub(super) fn report(
    start: Instant,
    window: Window,
    read: &[(Duration, Instant)],
    ages: &[Duration],
    reference: Duration,
) {
    for i in 0..COUNT {
        let resume = start + WARMUP + PERIOD * i + PAUSE;
        let first = read.partition_point(|v| v.1 < resume);
        let limit = read.partition_point(|v| v.1 < resume + (PERIOD - PAUSE));
        if first == limit {
            println!("period {window:?} index={i} no_reads fresh_ms=unresolved");
            continue;
        }
        let stale = ages[first..limit]
            .iter()
            .filter(|&&age| age > reference + due(1))
            .count();
        let fresh = fresh_ms(
            start,
            resume,
            &read[first..limit],
            &ages[first..limit],
            reference,
        );
        println!(
            "period {window:?} index={i} gap_ms={:.2} first_after_ms={:.2} first_age_ms={:.2} stale_reads={stale} fresh_ms={fresh}",
            ms(read[first].1 - read[first - 1].1),
            ms(read[first].1 - resume),
            ms(ages[first]),
        );
    }
}

#[test]
fn service_resumes_without_losing_bytes_or_charging_the_same_pause_twice() {
    let t = Instant::now();
    assert_eq!(finish(t, t - MS, MS), t);
    assert_eq!(finish(t, t - MS, 2 * MS), t + PAUSE + MS);
    let first = finish(t, t + 20 * MS, MS);
    assert_eq!(first, t + PAUSE + MS);
    assert_eq!(finish(t, first, MS), first + MS);
    assert_eq!(finish(t, t + PERIOD, MS), t + PERIOD + PAUSE + MS);
    assert_eq!(finish(t, t, PERIOD * COUNT), t + (PERIOD + PAUSE) * COUNT);
    let done = t + PERIOD * COUNT;
    assert_eq!(finish(t, done, MS), done + MS);
}

#[test]
fn streak_excludes_old_captures_and_cannot_span_two_events() {
    let t = Instant::now();
    let resume = t + WARMUP + PAUSE;
    let samples = (0..6)
        .map(|i| (WARMUP + PAUSE - MS + due(i), resume - MS + due(i) + 10 * MS))
        .collect::<Vec<_>>();
    let score = |n| fresh_ms(t, resume, &samples[..n], &[10 * MS; 6][..n], 10 * MS);
    assert_eq!(score(5), "unresolved");
    assert_eq!(score(6), "25.67");
}

#[tokio::test]
#[ignore = "local-only periodic delayed forward service and final static delivery"]
async fn periodic_service_recovery() {
    // All arms acknowledge every complete read, without simulated decode.
    // B caps outstanding frames at four. C also withholds slots on late
    // receipts and restores them on fresh receipts.
    let arms = [
        Window::Cursor512Receipts,
        Window::Cursor512Bounded,
        Window::Cursor512Age,
    ];
    for window in arms {
        assert!(window.receipts() && window.motion() && !window.full_credit());
    }
    report_header();
    for &window in arms.iter().chain(arms.iter().rev()) {
        timeout(Duration::from_secs(8), trial(Fault::Periodic, window, true))
            .await
            .unwrap();
    }
    for window in arms {
        timeout(
            Duration::from_secs(8),
            trial(Fault::PeriodicStatic, window, true),
        )
        .await
        .unwrap();
    }
}
