use directories::ProjectDirs;
use display_protocol::{DisplayMode, SessionKind};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;

const CONFIG_VERSION: u16 = 1;
const MAX_CONFIG_BYTES: u64 = 4096;
const MAX_DEVICE_NAME_BYTES: usize = 63;

pub use display_protocol::{
    REFRESH_RATES as DISPLAY_REFRESH_RATES, STANDARD_RESOLUTIONS as DISPLAY_RESOLUTIONS,
};

pub fn supports_desktop_mode(mode: DisplayMode) -> bool {
    mode.matches_presets(&DISPLAY_RESOLUTIONS, &DISPLAY_REFRESH_RATES)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    version: u16,
    device_name: String,
    #[serde(default)]
    pub appearance: Appearance,
    #[serde(default = "default_kind")]
    pub default_kind: SessionKind,
    #[serde(default = "default_mode")]
    pub default_mode: DisplayMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_accept_trusted_displays: bool,
}

fn default_kind() -> SessionKind {
    SessionKind::Extend
}

fn default_mode() -> DisplayMode {
    DisplayMode {
        width: 1280,
        height: 720,
        refresh_millihertz: 60_000,
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("no per-user configuration directory is available")]
    NoDirectory,
    #[error("device name must be 1–63 UTF-8 bytes with no control characters")]
    InvalidName,
    #[error("choose a supported resolution and a refresh rate of 30 or 60 Hz")]
    InvalidMode,
    #[error("configuration exceeds the size limit")]
    TooLarge,
    #[error("unsupported configuration version {0}")]
    Version(u16),
    #[error("could not read or write configuration")]
    Io(#[from] io::Error),
    #[error("invalid configuration JSON")]
    Json(#[from] serde_json::Error),
}

impl Config {
    pub fn new(device_name: &str) -> Result<Self, ConfigError> {
        let config = Self {
            version: CONFIG_VERSION,
            device_name: device_name.trim().into(),
            appearance: Appearance::System,
            default_kind: default_kind(),
            default_mode: default_mode(),
            auto_accept_trusted_displays: false,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn set_device_name(&mut self, name: &str) -> Result<(), ConfigError> {
        let name = name.trim();
        validate_name(name)?;
        self.device_name = name.into();
        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(ConfigError::Version(self.version));
        }
        validate_name(&self.device_name)?;
        if !supports_desktop_mode(self.default_mode) {
            return Err(ConfigError::InvalidMode);
        }
        Ok(())
    }

    pub fn path() -> Result<PathBuf, ConfigError> {
        Self::path_for("Local Display")
    }

    pub fn path_for(application_name: &str) -> Result<PathBuf, ConfigError> {
        let dirs =
            ProjectDirs::from("local", "", application_name).ok_or(ConfigError::NoDirectory)?;
        Ok(dirs.config_dir().join("settings.json"))
    }

    pub fn load(path: &Path) -> Result<Option<Self>, ConfigError> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let config: Self = serde_json::from_slice(&bytes)?;
        config.validate()?;
        Ok(Some(config))
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(staged.as_file_mut(), self)?;
        staged.write_all(b"\n")?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<(), ConfigError> {
    if name.is_empty()
        || name != name.trim()
        || name.len() > MAX_DEVICE_NAME_BYTES
        || name.chars().any(char::is_control)
    {
        return Err(ConfigError::InvalidName);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_replaces_without_leaving_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Config::load(&path).unwrap(), None);
        for name in ["First Display", "Écran supplémentaire"] {
            let config = Config::new(name).unwrap();
            config.save(&path).unwrap();
            assert_eq!(Config::load(&path).unwrap(), Some(config));
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn rejects_invalid_input_and_limits_file_reads() {
        assert!(matches!(Config::new("a\nb"), Err(ConfigError::InvalidName)));
        assert!(matches!(
            Config::new(&"é".repeat(32)),
            Err(ConfigError::InvalidName)
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, vec![0; 4097]).unwrap();
        assert!(matches!(Config::load(&path), Err(ConfigError::TooLarge)));
        fs::write(&path, r#"{"version":2,"device_name":"Display"}"#).unwrap();
        assert!(matches!(Config::load(&path), Err(ConfigError::Version(2))));
    }

    #[test]
    fn legacy_preferences_keep_the_name_and_get_display_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, r#"{"version":1,"device_name":"Work Mac"}"#).unwrap();

        let config = Config::load(&path).unwrap().unwrap();
        assert_eq!(config.device_name(), "Work Mac");
        assert_eq!(config.appearance, Appearance::System);
        assert_eq!(config.default_kind, display_protocol::SessionKind::Extend);
        assert_eq!(config.default_mode.width, 1280);
        assert_eq!(config.default_mode.height, 720);
        assert_eq!(config.default_mode.refresh_millihertz, 60_000);
        assert!(!config.auto_accept_trusted_displays);
    }

    #[test]
    fn saving_a_new_device_name_preserves_display_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let mut config = Config::new("Work Mac").unwrap();
        config.appearance = Appearance::Dark;
        config.default_kind = display_protocol::SessionKind::Mirror;
        config.auto_accept_trusted_displays = true;
        config.default_mode = display_protocol::DisplayMode {
            width: 2560,
            height: 1440,
            refresh_millihertz: 30_000,
        };
        config.save(&path).unwrap();

        let mut config = Config::load(&path).unwrap().unwrap();
        assert!(config.set_device_name("\n").is_err());
        assert_eq!(config.device_name(), "Work Mac");
        config.set_device_name("  Studio Mac  ").unwrap();
        config.save(&path).unwrap();

        let restored = Config::load(&path).unwrap().unwrap();
        assert_eq!(restored.device_name(), "Studio Mac");
        assert_eq!(restored.appearance, Appearance::Dark);
        assert_eq!(restored.default_kind, display_protocol::SessionKind::Mirror);
        assert!(restored.auto_accept_trusted_displays);
        assert_eq!(restored.default_mode.width, 2560);
        assert_eq!(restored.default_mode.height, 1440);
        assert_eq!(restored.default_mode.refresh_millihertz, 30_000);
    }

    #[test]
    fn rejects_persisted_display_defaults_outside_the_supported_modes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(
            &path,
            r#"{"version":1,"device_name":"Work Mac","default_mode":{"width":1280,"height":720,"refresh_millihertz":50000}}"#,
        )
        .unwrap();
        assert!(matches!(Config::load(&path), Err(ConfigError::InvalidMode)));
    }
}
