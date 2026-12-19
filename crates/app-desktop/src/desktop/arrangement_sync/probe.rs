use super::*;

// Signed debug trusted-peer or local loopback trial, one built-in host.
// Scratch preferences never touch production placement files.
pub(crate) fn probe_placement(
    status: tokio::sync::watch::Receiver<crate::session::HostProgress>,
    pin: Pin,
    store: std::ffi::OsString,
) -> Result<(), &'static str> {
    use crate::session::HostProgress;
    use display_protocol::SessionKind;
    use std::{path::Path, thread};
    let dir = Path::new(&store)
        .canonicalize()
        .map_err(|_| "missing test directory")?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/dev/perf")
        .canonicalize()
        .map_err(|_| "missing trial root")?;
    if !dir.starts_with(root) || dir.file_name() != Some("layout-probe".as_ref()) {
        return Err("invalid scratch store");
    }
    let (mode, id) = loop {
        if status.has_changed().is_err() {
            return Err("host stopped");
        }
        if let HostProgress::Active {
            kind: SessionKind::Extend,
            mode,
            display_id,
            ..
        } = *status.borrow()
        {
            break (mode, display_id);
        }
        thread::sleep(Duration::from_millis(100));
    };
    let before = topology::snapshot().ok_or("missing topology")?;
    if before.len() != 2 || !before[0].main || before[1].id != id || !before[0].is_built_in() {
        return Err("requires only built-in host");
    }
    let (key, initial, lease) = layout(&before, id).ok_or("unowned extension")?;
    let store = Placements::for_peer(&dir, &pin);
    let saved = store.lookup(&key).map_err(|_| "invalid store")?;
    let store = SessionStore::new(Ok(store));
    let owner = (id, pin);
    let active = BTreeMap::from([(owner, store.clone())]);
    let mut observer = Observer::default();
    let mut report = observer.poll(&active, None);
    let check = |report: &Report, target: Origin| {
        if report.finished.as_ref().is_some_and(Option::is_some)
            || layout(&report.snapshot, id) != Some((key.clone(), target, lease))
        {
            return Err("unconfirmed origin");
        }
        Ok(())
    };
    check(&report, saved.unwrap_or(initial))?;
    if let Some((x, y)) = saved {
        tracing::info!(
            x,
            y,
            changed = initial != (x, y),
            "placement trial restored"
        );
        return Ok(());
    }
    let mut canvas = crate::desktop::arrangement::Arrangement::default();
    // Start during the workload, after its first receiver report.
    thread::sleep(Duration::from_secs(13));
    // Drop just outside the target. Verify that the actual canvas snapped
    // the gap closed, preserving the partial offset along the other axis.
    for (x, y, dx, dy) in [
        (-before[1].width, -119., -24., 0.),
        (170., -before[1].height, 0., -24.),
        (before[0].width, 105., 24., 0.),
        (-150., before[0].height, 0., 24.),
    ] {
        if status.has_changed().is_err()
            || !matches!(*status.borrow(), HostProgress::Active{display_id,..} if display_id==id)
        {
            return Err("lost session");
        }
        canvas.update_production(
            Desktop::canvas_displays(
                report.snapshot.clone(),
                &[(SessionKind::Extend, mode, id)],
                &BTreeMap::from([(id, "Test display")]),
            ),
            false,
        );
        let origin = canvas
            .probe_drag(id, x + dx, y + dy)
            .ok_or("drag refused")?;
        report = observer.poll(
            &active,
            Some(Proposal {
                owner,
                origin,
                expected: report.snapshot,
            }),
        );
        check(&report, (x as i32, y as i32))?;
        canvas.finish_apply(None);
        tracing::info!(x = origin.0, y = origin.1, "placement trial moved");
        thread::sleep(Duration::from_millis(1500));
    }
    // Change Quartz independently of the observer, then let a plain poll
    // discover and save it. This is not a System Settings automation test.
    let external = (before[0].width as i32, -91);
    let generation = topology::generation();
    topology::move_extension(&report.snapshot, id, external.0, external.1)
        .map_err(|_| "external edit failed")?;
    thread::sleep(Duration::from_millis(350));
    let observed = observer.poll(&active, None);
    check(&observed, external)?;
    if store.with(|store| store.lookup(&key)).ok() != Some(Some(external)) {
        return Err("external origin was not saved");
    }
    tracing::info!(
        x = external.0,
        y = external.1,
        notified = generation != topology::generation(),
        "placement trial complete"
    );
    Ok(())
}
