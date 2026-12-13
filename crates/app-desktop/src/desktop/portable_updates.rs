use super::*;
use display_update::https::ReleaseClient;
use display_update::{Architecture, Channel, InstalledVersion, Platform, Release, Version};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

const START_DELAY: Duration = Duration::from_secs(10);
const SCHEDULE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const AVAILABLE_NOTICE: &str = "A Local Display update is available in Settings.";

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Preferences {
    automatic: bool,
    preview: bool,
    skipped: Option<String>,
    last_automatic_check: Option<u64>,
}

impl Preferences {
    fn load(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 4096 {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(temporary.as_file_mut(), self)?;
        temporary.write_all(b"\n")?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

pub(super) struct PortableUpdates {
    client: Arc<ReleaseClient>,
    installed: Version,
    os_version: [u32; 3],
    settings_path: PathBuf,
    preferences: Preferences,
    pub(super) available: Option<Release>,
    pub(super) saved: Option<PathBuf>,
    pub(super) status: Option<String>,
    pub(super) busy: bool,
}

impl PortableUpdates {
    pub(super) fn new() -> Option<Self> {
        if !cfg!(target_arch = "x86_64") {
            return None;
        }
        let preview = option_env!("LOCAL_DISPLAY_WINDOWS_PREVIEW")?
            .parse::<u16>()
            .ok()?;
        let installed =
            Version::parse(&format!("{}-preview.{preview}", env!("CARGO_PKG_VERSION"))).ok()?;
        let mut public_key = [0; 32];
        hex::decode_to_slice(
            option_env!("LOCAL_DISPLAY_UPDATE_PUBLIC_KEY")?,
            &mut public_key,
        )
        .ok()?;
        let client = ReleaseClient::new(
            option_env!("LOCAL_DISPLAY_UPDATE_MANIFEST_URL")?
                .parse()
                .ok()?,
            option_env!("LOCAL_DISPLAY_UPDATE_SIGNATURE_URL")?
                .parse()
                .ok()?,
            public_key,
        )
        .ok()?;
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..OSVERSIONINFOW::default()
        };
        // SAFETY: RtlGetVersion fills an initialized writable struct of the size specified.
        if unsafe { RtlGetVersion(&mut info) } != 0 {
            return None;
        }
        let settings_path = crate::app_profile::settings_path()
            .ok()?
            .with_file_name("update-preferences.json");
        Some(Self {
            client: Arc::new(client),
            installed,
            os_version: [info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber],
            preferences: Preferences::load(&settings_path).unwrap_or_default(),
            settings_path,
            available: None,
            saved: None,
            status: None,
            busy: false,
        })
    }

    pub(super) fn installed_version(&self) -> &Version {
        &self.installed
    }

    pub(super) fn automatic(&self) -> bool {
        self.preferences.automatic
    }

    pub(super) fn preview(&self) -> bool {
        self.preferences.preview
    }

    fn save_preferences(&mut self, preferences: Preferences) -> bool {
        if preferences.save(&self.settings_path).is_err() {
            self.status = Some("Update preferences could not be saved.".into());
            return false;
        }
        self.preferences = preferences;
        true
    }
}

impl Desktop {
    pub(super) fn schedule_update_checks(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(START_DELAY).await;
            loop {
                if view
                    .update(cx, |view, cx| view.check_portable_updates(false, cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(SCHEDULE_INTERVAL).await;
            }
        })
        .detach();
    }

    pub(super) fn set_portable_update_automatic(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(update) = self.portable_updates.as_mut().filter(|update| !update.busy) else {
            return;
        };
        let mut preferences = update.preferences.clone();
        if preferences.automatic == enabled {
            return;
        }
        preferences.automatic = enabled;
        preferences.last_automatic_check = None;
        if update.save_preferences(preferences) && enabled {
            self.check_portable_updates(false, cx);
        }
        cx.notify();
    }

    pub(super) fn set_portable_update_channel(&mut self, preview: bool, cx: &mut Context<Self>) {
        let Some(update) = self.portable_updates.as_mut().filter(|update| !update.busy) else {
            return;
        };
        let mut preferences = update.preferences.clone();
        preferences.preview = preview;
        preferences.skipped = None;
        if update.save_preferences(preferences) {
            update.available = None;
            update.status = None;
        }
        cx.notify();
    }

    pub(super) fn defer_portable_update(&mut self, skip: bool, cx: &mut Context<Self>) {
        let Some(update) = self.portable_updates.as_mut().filter(|update| !update.busy) else {
            return;
        };
        if skip && let Some(release) = &update.available {
            let mut preferences = update.preferences.clone();
            preferences.skipped = Some(release.version().to_string());
            if !update.save_preferences(preferences) {
                cx.notify();
                return;
            }
        }
        update.available = None;
        update.status = None;
        if self
            .notice
            .as_ref()
            .is_some_and(|(message, _)| message == AVAILABLE_NOTICE)
        {
            self.notice = None;
        }
        cx.notify();
    }

    pub(super) fn check_portable_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.session_busy(cx) {
            return;
        }
        let Some(update) = self
            .portable_updates
            .as_mut()
            .filter(|update| !update.busy && (manual || update.automatic()))
        else {
            return;
        };
        if !manual {
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return;
            };
            let now = now.as_secs();
            if update
                .preferences
                .last_automatic_check
                .and_then(|previous| now.checked_sub(previous))
                .is_some_and(|elapsed| elapsed < CHECK_INTERVAL.as_secs())
            {
                return;
            }
            update.preferences.last_automatic_check = Some(now);
            let _ = update.preferences.save(&update.settings_path);
        }
        let client = update.client.clone();
        let installed = InstalledVersion {
            version: update.installed.clone(),
            platform: Platform::Windows,
            architecture: Architecture::X86_64,
            os_version: update.os_version,
            channel: if update.preview() {
                Channel::Preview
            } else {
                Channel::Stable
            },
            development: false,
        };
        let skipped = update
            .preferences
            .skipped
            .as_deref()
            .and_then(|version| Version::parse(version).ok());
        update.busy = true;
        if manual {
            update.status = Some("Checking for updates…".into());
        }
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let runtime = update_runtime()?;
                    runtime.block_on(client.check(&installed, skipped.as_ref()))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let session_busy = view.session_busy(cx);
                let Some(update) = view.portable_updates.as_mut() else {
                    return;
                };
                update.busy = false;
                update.status = match result {
                    Ok(available) => {
                        let newly_available = available.as_ref().is_some_and(|release| {
                            update
                                .available
                                .as_ref()
                                .is_none_or(|earlier| earlier.version() != release.version())
                        });
                        if newly_available && !session_busy && view.notice.is_none() {
                            view.notice = Some((AVAILABLE_NOTICE.into(), false));
                        }
                        update.available = available;
                        (manual && update.available.is_none())
                            .then(|| "No compatible update is available.".into())
                    }
                    Err(error) => {
                        update.available = None;
                        Some(format!("Update check failed. {error}."))
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_portable_update(&mut self, cx: &mut Context<Self>) {
        if self.session_busy(cx) {
            return;
        }
        let Some(update) = self.portable_updates.as_mut().filter(|update| !update.busy) else {
            return;
        };
        let Some(release) = update.available.clone() else {
            return;
        };
        let Some(dirs) = directories::UserDirs::new() else {
            update.status = Some("A folder for the download is unavailable.".into());
            cx.notify();
            return;
        };
        let name = format!("local-display-{}-windows-x64.zip", release.version());
        let destination = cx.prompt_for_new_path(
            dirs.download_dir().unwrap_or_else(|| dirs.home_dir()),
            Some(&name),
        );
        let client = update.client.clone();
        update.busy = true;
        update.saved = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let path = match destination.await {
                Ok(Ok(Some(path))) => Ok(Some(path)),
                Ok(Ok(None)) | Err(_) => Ok(None),
                Ok(Err(_)) => Err("The download destination could not be selected.".to_owned()),
            };
            let outcome = match path {
                Ok(Some(path))
                    if path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) =>
                {
                    if view
                        .update(cx, |view, cx| view.session_busy(cx))
                        .unwrap_or(true)
                    {
                        Err("Finish the display session before downloading.".to_owned())
                    } else {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(update) = &mut view.portable_updates {
                                update.status =
                                    Some("Downloading and verifying the update…".into());
                                cx.notify();
                            }
                        });
                        cx.background_executor()
                            .spawn(async move {
                                let runtime = update_runtime()?;
                                runtime.block_on(client.download(&release, &path))
                            })
                            .await
                            .map(Some)
                            .map_err(|error| format!("Download failed. {error}."))
                    }
                }
                Ok(Some(_)) => Err("Choose a .zip filename for the update.".into()),
                Ok(None) => Ok(None),
                Err(message) => Err(message),
            };
            let _ = view.update(cx, |view, cx| {
                let Some(update) = view.portable_updates.as_mut() else {
                    return;
                };
                update.busy = false;
                update.status = match outcome {
                    Ok(Some(path)) => {
                        update.saved = Some(path);
                        Some("Verified ZIP saved. Extract it to install the update.".into())
                    }
                    Ok(None) => None,
                    Err(message) => Some(message),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

fn update_runtime() -> Result<tokio::runtime::Runtime, display_update::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| display_update::Error::Network)
}
