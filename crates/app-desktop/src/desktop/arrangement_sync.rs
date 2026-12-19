//! The GPUI canvas only submits proposals. Serialize observations, moves and
//! restore on one worker, including while receivers are active on other pages.
use super::{Desktop, Page, Pin};
use display_core::placement::{Layout, Monitor, Placements};
use display_platform_macos::display_topology::{self as topology, Display};
use gpui::Context;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

type Owner = (u32, Pin);
type Origin = (i32, i32);
type Active = BTreeMap<Owner, SessionStore>;
type PlacementFile = Result<Placements, io::ErrorKind>;

struct Proposal {
    owner: Owner,
    origin: Origin,
    expected: Vec<Display>,
}

pub(super) struct Watch {
    active: watch::Sender<Active>,
    submit: mpsc::Sender<Proposal>,
    snapshot: Vec<Display>,
    retiring: BTreeSet<u32>,
    _task: gpui::Task<()>,
}

// A canceled GPUI future may still have a filesystem operation running.
// Invalidate this handle before deleting preferences on forget. Hold it
// across file access only, never across a WindowServer transaction.
#[derive(Clone, Default)]
struct SessionStore(Arc<Mutex<Option<PlacementFile>>>);

impl SessionStore {
    fn new(placements: io::Result<Placements>) -> Self {
        Self(Arc::new(Mutex::new(Some(
            placements.map_err(|error| error.kind()),
        ))))
    }

    fn with<T>(&self, f: impl FnOnce(&Placements) -> io::Result<T>) -> io::Result<T> {
        let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        f(store
            .as_ref()
            .ok_or(io::ErrorKind::NotConnected)?
            .as_ref()
            .map_err(|kind| *kind)?)
    }

    fn is_active(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    fn invalidate(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for store in self.active.borrow().values() {
            store.invalidate();
        }
    }
}

fn preferences(pin: Pin) -> io::Result<Placements> {
    let config = crate::app_profile::settings_path().map_err(io::Error::other)?;
    Ok(Placements::for_peer(
        config.parent().ok_or(io::ErrorKind::NotFound)?,
        &pin,
    ))
}

pub(super) fn forget(pin: Pin) -> io::Result<()> {
    preferences(pin)?.forget()
}

fn layout(snapshot: &[Display], id: u32) -> Option<(Layout, Origin, u64)> {
    let remote = snapshot.iter().find(|d| d.id == id)?;
    let lease = remote.lease_id?;
    if snapshot.iter().any(|d| {
        d.mirrors.is_some()
            || [d.x, d.y, d.width, d.height]
                .into_iter()
                .any(|n| n.fract() != 0.)
    }) {
        return None;
    }
    let hosts = snapshot
        .iter()
        .filter(|d| !d.is_local_extension() && d.id != id)
        .map(|d| {
            Some(Monitor {
                identity: d.stable_id?,
                main: d.main,
                origin: (d.x as i32, d.y as i32),
                size: (d.width as u32, d.height as u32),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((
        Layout::new(hosts, (remote.width as u32, remote.height as u32))?,
        (remote.x as i32, remote.y as i32),
        lease,
    ))
}

#[derive(Default)]
struct PlacementState {
    observed: Option<(Layout, Origin, u64)>,
    restore: Option<Origin>,
}

impl PlacementState {
    fn reconcile(
        &mut self,
        id: u32,
        store: &SessionStore,
        snapshot: &mut Vec<Display>,
        moved: bool,
        external: bool,
        topology_changed: bool,
    ) -> Option<String> {
        let mut error = None;
        let Some((key, origin, lease)) = layout(snapshot, id) else {
            return moved.then(|| "Moved for this session. Monitor identity unavailable.".into());
        };
        let previous = self.observed.as_ref();
        let new_lease = previous.is_none_or(|(_, _, serial)| *serial != lease);
        let prior_origin = previous
            .filter(|(prior, prev, serial)| *serial == lease && *prior == key && *prev != origin)
            .map(|(_, origin, _)| *origin);
        if moved || (external && prior_origin.is_some()) {
            self.restore = None;
            if store.with(|store| store.save(key, origin)).is_err() {
                error = Some("Position changed but could not be saved.".into());
            }
        } else {
            if new_lease {
                self.restore = match store.with(|store| store.restore(&key)) {
                    Ok(target) => target,
                    Err(_) => {
                        error = Some("Could not read the saved position.".into());
                        None
                    }
                };
            }
            // Quartz may temporarily move a survivor off its saved origin when
            // the display anchoring it disconnects. Recover it as soon as it fits.
            if !external && topology_changed && self.restore.is_none() {
                self.restore = prior_origin;
            }
            if (new_lease || topology_changed)
                && let Some((x, y)) = self.restore
            {
                if origin == (x, y) {
                    self.restore = None;
                } else {
                    match topology::move_extension(snapshot, id, x, y) {
                        Ok(live) => {
                            *snapshot = live;
                            self.restore = None;
                        }
                        // A saved position may need a second extension as an anchor.
                        // Retry when geometry changes, with the full native validation.
                        Err(topology::MoveError::InvalidLayout | topology::MoveError::Changed) => {}
                        Err(failure) => {
                            error = Some(failure.to_string());
                            self.restore = None;
                            if let Some(live) = topology::snapshot() {
                                *snapshot = live;
                            }
                        }
                    }
                }
            }
        }
        self.observed = layout(snapshot, id);
        error
    }
}

#[derive(Default)]
struct Observer {
    placements: BTreeMap<Owner, PlacementState>,
    previous: Vec<Display>,
    last_read: Vec<Display>,
}

struct Report {
    snapshot: Vec<Display>,
    // Some(None) clears previous errors after a successful transaction.
    finished: Option<Option<String>>,
}

fn same_displays(previous: &[Display], current: &[Display]) -> bool {
    previous.len() == current.len()
        && previous.iter().zip(current).all(|(a, b)| {
            (a.id, a.lease_id, a.main, a.mirrors, a.width, a.height)
                == (b.id, b.lease_id, b.main, b.mirrors, b.width, b.height)
        })
}

fn same_geometry(previous: &[Display], current: &[Display]) -> bool {
    same_displays(previous, current)
        && previous
            .iter()
            .zip(current)
            .all(|(a, b)| (a.x, a.y) == (b.x, b.y))
}

impl Observer {
    fn poll(&mut self, active: &Active, proposal: Option<Proposal>) -> Report {
        self.placements
            .retain(|owner, _| active.contains_key(owner));
        let mut finished = None;
        let mut moved = None;
        let mut snapshot = if let Some(request) = proposal {
            let (id, _) = request.owner;
            let result = if active
                .get(&request.owner)
                .is_some_and(SessionStore::is_active)
            {
                topology::move_extension(&request.expected, id, request.origin.0, request.origin.1)
            } else {
                Err(topology::MoveError::NotOwned)
            };
            match result {
                Ok(displays) => {
                    moved = Some(request.owner);
                    finished = Some(None);
                    Some(displays)
                }
                Err(error) => {
                    finished = Some(Some(error.to_string()));
                    topology::snapshot()
                }
            }
        } else {
            topology::snapshot()
        };
        let Some(snapshot) = snapshot.as_mut() else {
            return Report {
                snapshot: self.previous.clone(),
                finished,
            };
        };
        let topology_changed = !same_geometry(&self.last_read, snapshot);
        let external = finished.is_none() && same_displays(&self.previous, snapshot);
        self.last_read.clone_from(snapshot);
        for (&owner, store) in active {
            if store.is_active()
                && let Some(error) = self.placements.entry(owner).or_default().reconcile(
                    owner.0,
                    store,
                    snapshot,
                    moved == Some(owner),
                    external,
                    topology_changed,
                )
            {
                finished = Some(Some(error));
            }
        }
        self.previous.clone_from(snapshot);
        Report {
            snapshot: self.previous.clone(),
            finished,
        }
    }
}

impl Watch {
    fn sync_owners(&mut self, owners: &BTreeSet<Owner>) -> bool {
        self.active.send_if_modified(|active| {
            let prior_len = active.len();
            active.retain(|owner, store| {
                if owners.contains(owner) {
                    return true;
                }
                store.invalidate();
                self.retiring.insert(owner.0);
                false
            });
            let removed = prior_len != active.len();
            for &(id, pin) in owners {
                self.retiring.remove(&id);
                active
                    .entry((id, pin))
                    .or_insert_with(|| SessionStore::new(preferences(pin)));
            }
            removed || prior_len != active.len()
        })
    }

    fn update_snapshot(&mut self, snapshot: Vec<Display>) {
        self.retiring
            .retain(|id| snapshot.iter().any(|d| d.id == *id));
        self.snapshot = snapshot;
    }

    fn visible_snapshot(&self) -> Vec<Display> {
        self.snapshot
            .iter()
            .filter(|display| !self.retiring.contains(&display.id))
            .cloned()
            .collect()
    }
}

impl Desktop {
    pub(super) fn sync_displays(&mut self, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            return;
        }
        let host = self.hosting();
        let busy = host.as_ref().is_some_and(|host| host.read(cx).busy());
        if !busy && self.page != Page::Arrangement {
            self.display_watch = None;
            return;
        }
        let owners = host
            .as_ref()
            .map(|host| host.read(cx).active_extensions().collect())
            .unwrap_or_default();
        if let Some(watch) = &mut self.display_watch {
            if watch.sync_owners(&owners) {
                let visible = watch.visible_snapshot();
                self.update_arrangement(visible, cx);
            }
            return;
        }
        self.arrangement.cancel_interaction();
        self.arrangement.finish_apply(None);
        self.arrangement.mark_pending();
        let (submit, mut requests) = mpsc::channel(1);
        let (active, mut workers) = watch::channel(Active::new());
        let mut observer = Observer::default();
        let task = cx.spawn(async move |view, cx| {
            let background = cx.background_executor().clone();
            let mut proposal = None;
            loop {
                let active = workers.borrow_and_update().clone();
                let (next, report, generation) = background
                    .spawn(async move {
                        let generation = topology::generation();
                        let report = observer.poll(&active, proposal);
                        (observer, report, generation)
                    })
                    .await;
                observer = next;
                if view
                    .update(cx, |view, cx| {
                        let Some(watch) = view.display_watch.as_mut() else {
                            return;
                        };
                        watch.update_snapshot(report.snapshot);
                        let visible = watch.visible_snapshot();
                        if let Some(error) = report.finished {
                            view.arrangement.finish_apply(error);
                            cx.notify();
                        }
                        view.update_arrangement(visible, cx);
                    })
                    .is_err()
                {
                    break;
                }
                let last = Instant::now();
                proposal = loop {
                    tokio::select! {
                        command = requests.recv() => match command {
                            None => return,
                            Some(request) => break Some(request),
                        },
                        change = workers.changed() => {
                            if change.is_err() {
                                return;
                            }
                            break None;
                        },
                        _ = background.timer(Duration::from_millis(250)) => {
                            if last.elapsed() >= Duration::from_secs(2)
                                || topology::generation() != generation {
                                break None;
                            }
                        }
                    }
                };
            }
        });
        let mut watch = Watch {
            active,
            submit,
            snapshot: Vec::new(),
            retiring: BTreeSet::new(),
            _task: task,
        };
        watch.sync_owners(&owners);
        self.display_watch = Some(watch);
    }

    pub(super) fn apply_arrangement(&mut self, id: u32, x: i32, y: i32, cx: &mut Context<Self>) {
        if self.preview.is_none()
            && self.page == Page::Arrangement
            && let Some(watch) = &self.display_watch
            && let Some(owner) = self.hosting().and_then(|host| {
                host.read(cx)
                    .active_extensions()
                    .find(|(active, _)| *active == id)
            })
            && watch.active.borrow().contains_key(&owner)
            && watch
                .snapshot
                .iter()
                .any(|d| d.id == id && d.lease_id.is_some())
            && watch
                .submit
                .try_send(Proposal {
                    owner,
                    origin: (x, y),
                    expected: watch.snapshot.clone(),
                })
                .is_ok()
        {
            return;
        }
        self.arrangement.finish_apply(Some(
            "Display unavailable. Check the active session.".into(),
        ));
        cx.notify();
    }
}

#[cfg(debug_assertions)]
mod probe;
#[cfg(debug_assertions)]
pub(crate) use probe::probe_placement;

#[cfg(test)]
mod tests {
    use super::*;
    fn display(id: u32) -> Display {
        Display {
            id,
            stable_id: Some(id.into()),
            lease_id: (id == 2).then_some(101),
            name: "".into(),
            x: if id == 2 { 1512. } else { 0. },
            y: 0.,
            width: 1512.,
            height: 982.,
            pixel_width: 3024,
            pixel_height: 1964,
            refresh_millihertz: None,
            main: id == 1,
            mirrors: None,
        }
    }
    #[test]
    fn retiring_one_owner_invalidates_its_store_and_hides_only_its_display() {
        let a = (2, [2; 32]);
        let b = (3, [3; 32]);
        let store =
            |pin| SessionStore::new(Ok(Placements::for_peer(std::path::Path::new("."), &pin)));
        let removed = store(a.1);
        let kept = store(b.1);
        let (active, _) = watch::channel(BTreeMap::from([(a, removed.clone()), (b, kept.clone())]));
        let (submit, _) = mpsc::channel(1);
        let mut watcher = Watch {
            active,
            submit,
            snapshot: vec![display(1), display(2), display(3)],
            retiring: BTreeSet::new(),
            _task: gpui::Task::ready(()),
        };
        assert!(watcher.sync_owners(&BTreeSet::from([b])));
        assert!(removed.with(|_| Ok(())).is_err());
        assert!(kept.with(|_| Ok(())).is_ok());
        assert_eq!(watcher.visible_snapshot(), [display(1), display(3)]);
        watcher.update_snapshot(vec![display(1), display(3)]);
        assert!(watcher.retiring.is_empty());
    }

    #[test]
    fn invalidated_store_cannot_recreate_preferences_after_forget() {
        let store = SessionStore::new(Ok(Placements::for_peer(
            std::path::Path::new("."),
            &[0; 32],
        )));
        let worker = store.clone();
        assert!(worker.with(|_| Ok(())).is_ok());
        store.invalidate();
        assert!(worker.with(|_| Ok(())).is_err());
    }

    #[test]
    fn other_extensions_do_not_change_saved_layout_keys() {
        let mut extension = display(3);
        extension.stable_id = Some(0xf405_0000_0001_0000_0003);
        extension.lease_id = Some(102);
        extension.x = -1512.;
        let mut screens = vec![display(1), display(2)];
        let base = layout(&screens, 2).unwrap();
        screens.push(extension.clone());
        assert_eq!(base, layout(&screens, 2).unwrap());
        let peer = layout(&screens, 3).unwrap();
        screens[1].stable_id = Some(0xf405_0000_0001_0000_0002);
        let peer_with_only_physical_anchor = layout(&screens, 3).unwrap();
        assert_eq!(peer_with_only_physical_anchor.0, base.0);
        assert_ne!(peer.0, peer_with_only_physical_anchor.0);
        screens[1].lease_id = None;
        assert_eq!(peer_with_only_physical_anchor, layout(&screens, 3).unwrap());
        screens.remove(1);
        assert_eq!(peer_with_only_physical_anchor, layout(&screens, 3).unwrap());
    }

    #[test]
    fn only_logical_geometry_and_persistent_host_identity_key_reconnects() {
        let mut screens = [display(1), display(2)];
        let (key, origin, lease) = layout(&screens, 2).unwrap();
        screens[0].id = 87;
        screens[1].id = 92;
        screens[1].lease_id = Some(102);
        screens[1].pixel_width = 1512;
        screens[1].x = -1512.;
        let (next, destination, other) = layout(&screens, 92).unwrap();
        assert_eq!(key, next);
        assert_ne!(origin, destination);
        assert_ne!(lease, other);
        screens[1].height = 960.;
        assert_ne!(key, layout(&screens, 92).unwrap().0);
        screens[0].stable_id = None;
        assert!(layout(&screens, 92).is_none());
    }
}
