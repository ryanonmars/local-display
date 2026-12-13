//! Local layout preferences. Caller supplies a verified receiver certificate
//! pin, never an address or advertised name. A preference grants no authority
//! to move anything. Backends must still validate live ownership and geometry.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Monitor {
    pub identity: u128,
    pub main: bool,
    pub origin: (i32, i32),
    pub size: (u32, u32),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Layout {
    hosts: Vec<Monitor>,
    extension_size: (u32, u32),
}

impl Layout {
    /// Only desktop geometry matters. A refresh or pixel-density change alone
    /// need not invalidate a shared edge. Ambiguous monitors are never guessed.
    pub fn new(mut hosts: Vec<Monitor>, extension_size: (u32, u32)) -> Option<Self> {
        hosts.sort_unstable_by_key(|d| d.identity);
        let valid = |(w, h)| w > 0 && h > 0;
        (valid(extension_size)
            && hosts.len() <= 64
            && hosts.iter().filter(|d| d.main).count() == 1
            && hosts.iter().all(|d| valid(d.size))
            && hosts
                .windows(2)
                .all(|pair| pair[0].identity != pair[1].identity))
        .then_some(Self {
            hosts,
            extension_size,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Placement {
    layout: Layout,
    origin: (i32, i32),
}

const MAX_BYTES: u64 = 128 * 1024;
const MAX_LAYOUTS: usize = 8;

/// Kept apart from user settings and trust. A damaged file or unavailable
/// preference directory must never prevent pairing, hosting or disconnection.
pub struct Placements(PathBuf);

impl Placements {
    pub fn for_peer(config_dir: &Path, pin: &[u8; 32]) -> Self {
        use std::fmt::Write;
        let mut name = String::with_capacity(69);
        for b in pin {
            write!(name, "{b:02x}").unwrap();
        }
        name.push_str(".json");
        Self(config_dir.join("arrangements").join(name))
    }

    fn read(&self) -> io::Result<Vec<Placement>> {
        let file = match fs::File::open(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            other => other?,
        };
        let mut data = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let entries: Vec<Placement> = serde_json::from_slice(&data)?;
        if entries.len() > MAX_LAYOUTS {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(entries)
    }

    pub fn lookup(&self, layout: &Layout) -> io::Result<Option<(i32, i32)>> {
        Ok(self
            .read()?
            .into_iter()
            .find(|entry| &entry.layout == layout)
            .map(|entry| entry.origin))
    }

    /// Prefer an exact saved workspace. Only infer an edge for a single,
    /// unchanged host. The backend still validates live adjacency and ownership.
    pub fn restore(&self, layout: &Layout) -> io::Result<Option<(i32, i32)>> {
        let entries = self.read()?;
        if let Some(exact) = entries.iter().find(|e| &e.layout == layout) {
            return Ok(Some(exact.origin));
        }
        let [host] = layout.hosts.as_slice() else {
            return Ok(None);
        };
        let Some(last) = entries
            .iter()
            .rev()
            .find(|e| e.layout.hosts == layout.hosts)
        else {
            return Ok(None);
        };
        let (x, y) = (i64::from(last.origin.0), i64::from(last.origin.1));
        let (left, top) = (i64::from(host.origin.0), i64::from(host.origin.1));
        let right = left + i64::from(host.size.0);
        let bottom = top + i64::from(host.size.1);
        let (ow, oh) = last.layout.extension_size;
        let (nw, nh) = layout.extension_size;
        let (x, y) = if y < bottom
            && y + i64::from(oh.min(nh)) > top
            && (x + i64::from(ow) == left || x == right)
        {
            (
                if x == right {
                    right
                } else {
                    left - i64::from(nw)
                },
                y,
            )
        } else if x < right
            && x + i64::from(ow.min(nw)) > left
            && (y + i64::from(oh) == top || y == bottom)
        {
            (
                x,
                if y == bottom {
                    bottom
                } else {
                    top - i64::from(nh)
                },
            )
        } else {
            return Ok(None);
        };
        Ok(i32::try_from(x).ok().zip(i32::try_from(y).ok()))
    }

    pub fn save(&self, layout: Layout, origin: (i32, i32)) -> io::Result<()> {
        let mut entries = self.read()?;
        entries.retain(|entry| entry.layout != layout);
        entries.push(Placement { layout, origin });
        if entries.len() > MAX_LAYOUTS {
            entries.remove(0);
        }
        let parent = self.0.parent().expect("arrangements directory");
        fs::create_dir_all(parent)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(staged.as_file_mut(), &entries)?;
        if staged.as_file().metadata()?.len() > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        staged.as_file().sync_all()?;
        staged.persist(&self.0).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitors() -> Vec<Monitor> {
        vec![
            Monitor {
                identity: 1 << 96,
                main: true,
                origin: (0, 0),
                size: (1512, 982),
            },
            Monitor {
                identity: 9,
                main: false,
                origin: (1512, 23),
                size: (800, 600),
            },
        ]
    }

    #[test]
    fn reconnect_requires_peer_and_unambiguous_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let store = |key| Placements::for_peer(dir.path(), &[key; 32]);
        let layout = |hosts| Layout::new(hosts, (2560, 1440)).unwrap();
        store(1).save(layout(monitors()), (-2560, -150)).unwrap();
        let mut hosts = monitors();
        hosts.reverse();
        assert_eq!(
            store(1).lookup(&layout(hosts.clone())).unwrap(),
            Some((-2560, -150))
        );
        assert_eq!(store(2).lookup(&layout(hosts.clone())).unwrap(), None);
        hosts[0].origin.1 += 1;
        assert_eq!(store(1).lookup(&layout(hosts.clone())).unwrap(), None);
        hosts[0].identity = hosts[1].identity;
        assert!(Layout::new(hosts, (2560, 1440)).is_none());
        store(1).forget().unwrap();
        assert_eq!(store(1).lookup(&layout(monitors())).unwrap(), None);
    }

    #[test]
    fn preserve_a_shared_edge_on_resize_but_prefer_an_exact_layout() {
        let dir = tempfile::tempdir().unwrap();
        let store = Placements::for_peer(dir.path(), &[2; 32]);
        let size = |w, h| Layout::new(vec![monitors()[0].clone()], (w, h)).unwrap();
        store.save(size(1366, 1024), (-1366, 100)).unwrap();
        assert_eq!(store.restore(&size(1280, 720)).unwrap(), Some((-1280, 100)));
        store.save(size(1280, 720), (120, -720)).unwrap();
        assert_eq!(store.restore(&size(960, 540)).unwrap(), Some((120, -540)));
        assert_eq!(
            store.restore(&size(1366, 1024)).unwrap(),
            Some((-1366, 100))
        );
        store.save(size(1280, 720), (-1000, -720)).unwrap();
        assert_eq!(store.restore(&size(960, 540)).unwrap(), None);
        assert_eq!(
            store
                .restore(&Layout::new(monitors(), (1280, 720)).unwrap())
                .unwrap(),
            None
        );
    }

    #[test]
    fn bounded_history_separates_modes_and_rejects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let store = Placements::for_peer(dir.path(), &[1; 32]);
        let layout = |n| Layout::new(monitors(), (n, 1080)).unwrap();
        for n in 1..=9 {
            store.save(layout(n), (0, 982)).unwrap();
        }
        store.save(layout(9), (-9, 0)).unwrap();
        assert_eq!(store.lookup(&layout(1)).unwrap(), None);
        assert_eq!(store.lookup(&layout(2)).unwrap(), Some((0, 982)));
        assert_eq!(store.lookup(&layout(9)).unwrap(), Some((-9, 0)));
        fs::write(&store.0, b"bad").unwrap();
        assert!(store.lookup(&layout(9)).is_err());
        assert!(store.save(layout(9), (0, 982)).is_err());
    }
}
