//! Display selection is separate from a session's encoded dimensions. Monitor
//! scale belongs to the host; it is never applied to a mirror or sent to a sink.
use display_protocol::{
    DisplayMode, REFRESH_RATES, STANDARD_RESOLUTIONS, SessionKind, TABLET_EXTENSIONS,
    TELEVISION_RESOLUTIONS,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub type Pixels = (u16, u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Desktop,
    Phone,
    Tablet { extra_modes: bool },
    Television,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receiver {
    pub target: Target,
    /// Actual panel, long edge first. Absent on legacy peers.
    pub panel: Option<Pixels>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Scaling {
    #[default]
    Automatic,
    Sharp,
    Workspace,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub kind: SessionKind,
    /// None follows the receiver recommendation even if the panel changes.
    pub resolution: Option<Pixels>,
    pub refresh_millihertz: u32,
    pub scaling: Scaling,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Plan {
    pub kind: SessionKind,
    pub encoded: DisplayMode,
    pub workspace: Option<Workspace>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Workspace {
    pub backing: Pixels,
    pub points: (u16, u16),
    pub scale: u32,
}

impl Scaling {
    pub fn required(size: Pixels) -> Option<Self> {
        match size {
            (1280, 720) => Some(Self::Workspace), // 640 × 360 is not a usable workspace.
            (3840, 2160) => Some(Self::Sharp),    // 1x failed host activation checks.
            _ => None,
        }
    }
}

impl Receiver {
    pub fn resolutions(self, kind: SessionKind) -> impl Iterator<Item = Pixels> {
        let tablet = kind == SessionKind::Extend
            && matches!(self.target, Target::Tablet { extra_modes: true });
        let sizes = match self.target {
            Target::Desktop => STANDARD_RESOLUTIONS.as_slice(),
            Target::Television => TELEVISION_RESOLUTIONS.as_slice(),
            Target::Phone | Target::Tablet { .. } => &STANDARD_RESOLUTIONS[..3],
        };
        TABLET_EXTENSIONS
            .into_iter()
            .filter(move |_| tablet)
            .chain(sizes.iter().copied())
    }

    pub fn recommended(self, kind: SessionKind) -> Pixels {
        if let Some(panel) = self.panel
            && self.resolutions(kind).any(|r| r == panel)
        {
            return panel;
        }
        if kind == SessionKind::Extend
            && matches!(self.target, Target::Tablet { extra_modes: true })
        {
            return match self.panel {
                Some((w, h)) if w < 2048 || h < 1536 => (1600, 1200),
                _ => (2048, 1536),
            };
        }
        // Current phone offers are landscape. Choose the largest qualified
        // 16:9 preset within the panel; rotation stays aspect-fit on the sink.
        match self.target {
            Target::Tablet { .. } => (2560, 1440),
            Target::Phone => self.panel.map_or((1920, 1080), |(w, h)| {
                self.resolutions(kind)
                    .filter(|&(x, y)| x <= w && y <= h)
                    .last()
                    .unwrap_or((1280, 720))
            }),
            Target::Desktop | Target::Television => (1920, 1080),
        }
    }

    pub fn resolve(self, choice: Choice) -> Plan {
        let kind = choice.kind;
        let (width, height) = choice
            .resolution
            .filter(|resolution| self.resolutions(kind).any(|r| r == *resolution))
            .unwrap_or_else(|| self.recommended(kind));
        let workspace = (kind == SessionKind::Extend).then(|| {
            let scale = Scaling::required((width, height)).unwrap_or(choice.scaling);
            let scale = match (scale, (width, height)) {
                (Scaling::Workspace, _) | (Scaling::Automatic, (1600, 1200)) => 1,
                _ => 2,
            };
            Workspace {
                backing: (width, height),
                points: (width / scale, height / scale),
                scale: scale.into(),
            }
        });
        Plan {
            kind,
            encoded: DisplayMode {
                width,
                height,
                refresh_millihertz: choice.refresh_millihertz,
            },
            workspace,
        }
    }
}

impl Choice {
    pub fn for_receiver(mut self, receiver: Receiver) -> Self {
        if let Some(size) = self.resolution
            && !receiver.resolutions(self.kind).any(|r| r == size)
        {
            self.resolution = None;
        }
        self
    }

    /// Use independent, atomic preference files. Older apps can still read
    /// settings.json and a damaged preference cannot invalidate trust.
    pub fn path(root: &Path, pin: Option<&[u8; 32]>) -> PathBuf {
        use std::fmt::Write;
        let name = pin.map_or_else(
            || "defaults".to_owned(),
            |bytes| {
                let mut key = String::with_capacity(64);
                for b in bytes {
                    write!(&mut key, "{b:02x}").unwrap();
                }
                key
            },
        );
        root.join("display-modes").join(name).with_extension("json")
    }

    fn validate(self) -> io::Result<()> {
        if !REFRESH_RATES.contains(&self.refresh_millihertz)
            || self.resolution.is_some_and(|size| {
                !STANDARD_RESOLUTIONS.contains(&size)
                    && !(self.kind == SessionKind::Extend && TABLET_EXTENSIONS.contains(&size))
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported display settings",
            ));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        let file = match fs::File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let mut data = Vec::new();
        file.take(1025).read_to_end(&mut data)?;
        if data.len() > 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let choice: Self = serde_json::from_slice(&data)?;
        choice.validate()?;
        Ok(Some(choice))
    }

    pub fn save(self, path: &Path) -> io::Result<()> {
        self.validate()?;
        let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, &self)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn forget(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const AUTO: Choice = Choice {
        kind: SessionKind::Extend,
        resolution: None,
        refresh_millihertz: 60000,
        scaling: Scaling::Automatic,
    };
    const PAD: Receiver = Receiver {
        target: Target::Tablet { extra_modes: true },
        panel: Some((2732, 2048)),
    };

    #[test]
    fn logical_coordinates_never_change_encoded_pixels() {
        assert_eq!(PAD.resolve(AUTO).workspace.unwrap().points, (1366, 1024));
        for resolution in PAD.resolutions(AUTO.kind) {
            for refresh_millihertz in REFRESH_RATES {
                let choice = Choice {
                    resolution: Some(resolution),
                    refresh_millihertz,
                    ..AUTO
                };
                let sharp = PAD.resolve(Choice {
                    scaling: Scaling::Sharp,
                    ..choice
                });
                let space = PAD.resolve(Choice {
                    scaling: Scaling::Workspace,
                    ..choice
                });
                assert_eq!(sharp.encoded, space.encoded);
                assert_eq!(space.workspace.unwrap().points, resolution);
                let ws = sharp.workspace.unwrap();
                assert_eq!(ws.backing, resolution);
                assert_eq!(ws.scale, if resolution == (1280, 720) { 1 } else { 2 });
                assert_eq!(
                    ws.points,
                    (
                        resolution.0 / ws.scale as u16,
                        resolution.1 / ws.scale as u16
                    )
                );
            }
        }
        assert_eq!(
            PAD.resolve(Choice {
                resolution: Some((2560, 1440)),
                ..AUTO
            })
            .workspace
            .unwrap()
            .points,
            (1280, 720)
        );
    }

    #[test]
    fn restrict_offers_to_capabilities_and_mirror_never_changes_a_monitor() {
        let mirror = Choice {
            kind: SessionKind::Mirror,
            resolution: Some((2732, 2048)),
            ..AUTO
        };
        assert!(PAD.resolve(mirror).workspace.is_none());
        assert_eq!(mirror.for_receiver(PAD).resolution, None);
        for target in [Target::Phone, Target::Tablet { extra_modes: false }] {
            let legacy = Receiver {
                target,
                panel: None,
            };
            assert_eq!(
                legacy.resolutions(AUTO.kind).collect::<Vec<_>>(),
                STANDARD_RESOLUTIONS[..3]
            );
        }
        let small = Receiver {
            target: Target::Phone,
            panel: Some((2340, 1080)),
        };
        assert_eq!(small.recommended(AUTO.kind), (1920, 1080));
        let desktop = Receiver {
            target: Target::Desktop,
            panel: Some((3840, 2160)),
        };
        assert_eq!(
            desktop
                .resolve(Choice {
                    scaling: Scaling::Workspace,
                    ..AUTO
                })
                .workspace
                .unwrap()
                .points,
            (1920, 1080)
        );
    }

    #[test]
    fn peer_files_are_separate_from_global_and_validate_before_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = Choice::path(dir.path(), Some(&[7; 32]));
        let global = Choice::path(dir.path(), None);
        AUTO.save(&global).unwrap();
        let custom = Choice {
            resolution: Some((2048, 1536)),
            ..AUTO
        };
        custom.save(&path).unwrap();
        assert_eq!(Choice::load(&path).unwrap(), Some(custom));
        Choice::forget(&path).unwrap();
        assert_eq!(Choice::load(&path).unwrap(), None);
        assert_eq!(Choice::load(&global).unwrap(), Some(AUTO));
        assert!(
            Choice {
                refresh_millihertz: 0,
                ..AUTO
            }
            .save(&path)
            .is_err()
        );
    }
}
