//! The GPUI canvas only submits proposals. Serialize observations, moves and
//! restore on one worker per active host, including while on other pages.
use super::{Desktop, Page, Pin};
use display_core::placement::{Layout, Monitor, Placements};
use display_platform_macos::display_topology::{self as topology, Display};
use gpui::Context;
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

type Owner = (u32, Pin);
type Origin = (i32, i32);

struct Proposal {
    id: u32,
    origin: Origin,
    expected: Vec<Display>,
}

pub(super) struct Watch {
    owner: Option<Owner>,
    submit: mpsc::Sender<Proposal>,
    snapshot: Vec<Display>,
    store: SessionStore,
    _task: gpui::Task<()>,
}

// A canceled GPUI future may still have a filesystem operation running.
// Invalidate this handle before deleting preferences on forget. Hold it
// across file access only, never across a WindowServer transaction.
#[derive(Clone, Default)]
struct SessionStore(Arc<Mutex<Option<Placements>>>);

impl SessionStore {
    fn with<T>(&self, f: impl FnOnce(&Placements) -> io::Result<T>) -> io::Result<T> {
        let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        f(store.as_ref().ok_or(io::ErrorKind::NotConnected)?)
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
        self.store.invalidate();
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
        .filter(|d| d.id != id)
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
struct Observer {
    store: SessionStore,
    observed: Option<(Layout, Origin, u64)>,
    attempted: Option<u64>,
}

struct Report {
    snapshot: Vec<Display>,
    // Some(None) clears previous errors after a successful transaction.
    finished: Option<Option<String>>,
}

impl Observer {
    fn poll(&mut self, extension: Option<u32>, proposal: Option<Proposal>) -> Report {
        let mut finished = None;
        let mut snapshot = if let Some(request) = proposal {
            match topology::move_extension(
                &request.expected,
                request.id,
                request.origin.0,
                request.origin.1,
            ) {
                Ok(displays) => {
                    finished = Some(None);
                    displays
                }
                Err(error) => {
                    finished = Some(Some(error.to_string()));
                    topology::snapshot().unwrap_or_default()
                }
            }
        } else {
            topology::snapshot().unwrap_or_default()
        };
        if let Some(id) = extension {
            let moved = matches!(finished, Some(None));
            if let Some((key, origin, lease)) = layout(&snapshot, id) {
                let external = finished.is_none()
                    && self.observed.as_ref().is_some_and(|(prior, prev, serial)| {
                        *serial == lease && *prior == key && *prev != origin
                    });
                if moved || external {
                    if self.store.with(|store| store.save(key, origin)).is_err() {
                        finished = Some(Some("Position changed but could not be saved.".into()));
                    }
                } else if self.attempted != Some(lease) {
                    // Replaying on every refresh would fight changes made by
                    // the user in System Settings. Never retry a rejected move.
                    match self.store.with(|store| store.restore(&key)) {
                        Ok(Some((x, y))) if origin != (x, y) => {
                            match topology::move_extension(&snapshot, id, x, y) {
                                Ok(live) => snapshot = live,
                                Err(error) => {
                                    finished = Some(Some(error.to_string()));
                                    snapshot = topology::snapshot().unwrap_or_default();
                                }
                            }
                        }
                        Err(_) => {
                            finished = Some(Some("Could not read the saved position.".into()))
                        }
                        _ => {}
                    }
                }
                self.attempted = Some(lease);
                self.observed = layout(&snapshot, id);
            } else if moved {
                finished = Some(Some(
                    "Moved for this session. Monitor identity unavailable.".into(),
                ));
            }
        }
        Report { snapshot, finished }
    }
}

impl Desktop {
    pub(super) fn sync_displays(&mut self, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            return;
        }
        let owner = self
            .hosting()
            .and_then(|host| host.read(cx).active_extension());
        if owner.is_none() && self.page != Page::Arrangement {
            self.display_watch = None;
            return;
        }
        if self
            .display_watch
            .as_ref()
            .is_some_and(|watch| watch.owner == owner)
        {
            return;
        }
        self.arrangement.cancel_interaction();
        self.arrangement.finish_apply(None);
        self.arrangement.mark_pending();
        let (submit, mut requests) = mpsc::channel(1);
        let store = SessionStore(Arc::new(Mutex::new(
            owner.and_then(|(_, pin)| preferences(pin).ok()),
        )));
        let mut observer = Observer {
            store: store.clone(),
            ..Observer::default()
        };
        let task = cx.spawn(async move |view, cx| {
            let background = cx.background_executor().clone();
            let mut proposal = None;
            loop {
                let (next, report, generation) = background
                    .spawn(async move {
                        let generation = topology::generation();
                        let report = observer.poll(owner.map(|pair| pair.0), proposal);
                        (observer, report, generation)
                    })
                    .await;
                observer = next;
                if view
                    .update(cx, |view, cx| {
                        if let Some(watch) = view.display_watch.as_mut() {
                            watch.snapshot.clone_from(&report.snapshot);
                        }
                        if let Some(error) = report.finished {
                            view.arrangement.finish_apply(error);
                            cx.notify();
                        }
                        view.update_arrangement(report.snapshot, cx);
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
        self.display_watch = Some(Watch {
            owner,
            submit,
            store,
            snapshot: Vec::new(),
            _task: task,
        });
    }

    pub(super) fn apply_arrangement(&mut self, id: u32, x: i32, y: i32, cx: &mut Context<Self>) {
        if self.preview.is_none()
            && self.page == Page::Arrangement
            && let Some(watch) = &self.display_watch
            && let Some((active, pin)) = self
                .hosting()
                .and_then(|host| host.read(cx).active_extension())
            && active == id
            && watch.owner == Some((active, pin))
            && watch
                .snapshot
                .iter()
                .any(|d| d.id == id && d.lease_id.is_some())
            && watch
                .submit
                .try_send(Proposal {
                    id,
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
    fn invalidated_store_cannot_recreate_preferences_after_forget() {
        let store = SessionStore(Arc::new(Mutex::new(Some(Placements::for_peer(
            std::path::Path::new("."),
            &[0; 32],
        )))));
        let worker = store.clone();
        assert!(worker.with(|_| Ok(())).is_ok());
        store.invalidate();
        assert!(worker.with(|_| Ok(())).is_err());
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
