use directories::ProjectDirs;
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

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    version: u16,
    device_name: String,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("no per-user configuration directory is available")]
    NoDirectory,
    #[error("device name must be 1–63 UTF-8 bytes with no control characters")]
    InvalidName,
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
        };
        config.validate()?;
        Ok(config)
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(ConfigError::Version(self.version));
        }
        if self.device_name.is_empty()
            || self.device_name != self.device_name.trim()
            || self.device_name.len() > MAX_DEVICE_NAME_BYTES
            || self.device_name.chars().any(char::is_control)
        {
            return Err(ConfigError::InvalidName);
        }
        Ok(())
    }

    pub fn path() -> Result<PathBuf, ConfigError> {
        let dirs =
            ProjectDirs::from("local", "", "Local Display").ok_or(ConfigError::NoDirectory)?;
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
}
