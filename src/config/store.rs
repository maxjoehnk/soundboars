//! Loading and saving `config.toml` and the tab folders' folder files ([`super::files`]).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::files::{ConfigFile, FOLDER_FILE, FolderFile, TabFile};
use super::{CONFIG_PATH_ENV, Config, TabConfig};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("{path} is invalid, starting without it (the old file was kept as {backup}): {source}")]
    Corrupt {
        path: PathBuf,
        backup: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{path} is invalid, keeping the sounds' settings as they were: {source}")]
    Invalid {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("could not write {path}: {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("could not serialize the config: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("no config directory: neither $XDG_CONFIG_HOME nor $HOME is set")]
    NoConfigDir,
}

/// Loads and saves the config: `config.toml` and the folder file of every tab.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
    /// Each tab folder's folder file as last read or written ([`FolderFile::to_text`]; a missing
    /// one is the empty one). Only these are written, and only when their data changed, so a
    /// folder file changed on another device is never overwritten with data that didn't change
    /// here. A folder whose file couldn't be read isn't in here.
    synced: HashMap<PathBuf, String>,
}

impl ConfigStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            synced: HashMap::new(),
        }
    }

    /// `$SOUNDBOARS_CONFIG`, or `$XDG_CONFIG_HOME/soundboars/config.toml`.
    pub fn default_location() -> Result<Self, ConfigError> {
        if let Some(path) = std::env::var_os(CONFIG_PATH_ENV) {
            return Ok(Self::new(path.into()));
        }
        let dirs = directories::ProjectDirs::from("me", "maxjoehnk", "soundboars")
            .ok_or(ConfigError::NoConfigDir)?;
        Ok(Self::new(dirs.config_dir().join("config.toml")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved config. A missing file gives the defaults. An unreadable or invalid file also
    /// gives the defaults, plus the error to show; an invalid file is copied to `<path>.bak`
    /// first, so saving the defaults doesn't lose it. The same goes for each tab's folder file.
    pub fn load(&mut self) -> (Config, Vec<ConfigError>) {
        let file = match self.load_file() {
            Ok(file) => file,
            Err(error) => return (Config::default(), vec![error]),
        };
        let mut errors = Vec::new();
        let tabs = (file.tabs.into_iter())
            .map(|tab| {
                let (folder, error) = self.read_folder(&tab.path);
                errors.extend(error);
                tab.into_tab(folder)
            })
            .collect();
        let config = Config {
            injection: file.injection,
            settings: file.settings,
            target: file.target,
            tabs,
            device: file.device,
        };
        (config, errors)
    }

    /// A new tab for `dir`, with the folder file's data if it has one (e.g. from another
    /// device).
    pub fn load_tab(&mut self, dir: PathBuf) -> (TabConfig, Option<ConfigError>) {
        let (folder, error) = self.read_folder(&dir);
        let tab = TabFile {
            path: dir,
            ..TabFile::default()
        };
        (tab.into_tab(folder), error)
    }

    /// The folder file of `dir` if it changed since it was last read or written (by someone
    /// else), else `None`; also `None` if it's gone (the next save writes it again).
    pub fn reload_folder(&mut self, dir: &Path) -> Result<Option<FolderFile>, ConfigError> {
        let path = dir.join(FOLDER_FILE);
        let Some(text) = read_if_exists(&path)? else {
            return Ok(None);
        };
        let folder: FolderFile = toml::from_str(&text).map_err(|source| ConfigError::Invalid {
            path: path.clone(),
            source: Box::new(source),
        })?;
        let text = folder.to_text()?;
        if self.synced.get(dir) == Some(&text) {
            return Ok(None);
        }
        self.synced.insert(dir.to_owned(), text);
        Ok(Some(folder))
    }

    /// The folders whose data isn't in their folder file (it couldn't be read or written).
    pub fn has_unsynced(&self, config: &Config) -> bool {
        config.tabs.iter().any(|tab| self.is_unsynced(tab))
    }

    /// Writes the folder files whose data changed, then `config.toml`, each to a temporary file
    /// that is renamed over the real one, so a crash never leaves a half-written file behind. A
    /// folder whose file can't be written keeps its data in `config.toml`; a folder that doesn't
    /// exist (e.g. not mounted) is skipped without an error.
    pub fn save(&mut self, config: &Config) -> Vec<ConfigError> {
        let mut errors: Vec<ConfigError> = (config.tabs.iter())
            .filter_map(|tab| self.save_folder(tab).err())
            .collect();
        let file = ConfigFile::of(config, |tab| self.is_unsynced(tab));
        let written = toml::to_string_pretty(&file)
            .map_err(ConfigError::from)
            .and_then(|text| {
                if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                    let existed = dir.exists();
                    fs::create_dir_all(dir).map_err(|source| ConfigError::Write {
                        path: self.path.clone(),
                        source,
                    })?;
                    if !existed {
                        set_mode(dir, 0o700);
                    }
                }
                write_atomically(&self.path, &text, Some(0o600))
            });
        errors.extend(written.err());
        errors
    }

    fn load_file(&self) -> Result<ConfigFile, ConfigError> {
        match read_if_exists(&self.path)? {
            Some(text) => {
                toml::from_str(&text).map_err(|source| back_up_corrupt(&self.path, source))
            }
            None => Ok(ConfigFile::default()),
        }
    }

    /// The folder file of `dir`, remembering it as synced; `None` if there is none or it can't
    /// be read.
    fn read_folder(&mut self, dir: &Path) -> (Option<FolderFile>, Option<ConfigError>) {
        let path = dir.join(FOLDER_FILE);
        let read = read_if_exists(&path).and_then(|text| match text {
            Some(text) => toml::from_str::<FolderFile>(&text)
                .map(Some)
                .map_err(|source| back_up_corrupt(&path, source)),
            None => Ok(None),
        });
        let (folder, error) = match read {
            Ok(folder) => (folder, None),
            // Backed up, so it may be overwritten.
            Err(error @ ConfigError::Corrupt { .. }) => (None, Some(error)),
            // It may hold data this device doesn't know: it isn't written until it can be read.
            Err(error) => return (None, Some(error)),
        };
        match folder.clone().unwrap_or_default().to_text() {
            Ok(text) => {
                self.synced.insert(dir.to_owned(), text);
                (folder, error)
            }
            Err(serialize) => (folder, error.or(Some(serialize.into()))),
        }
    }

    fn save_folder(&mut self, tab: &TabConfig) -> Result<(), ConfigError> {
        let text = FolderFile::of(tab).to_text()?;
        match self.synced.get(&tab.path) {
            Some(synced) if *synced != text && tab.path.is_dir() => {
                write_atomically(&tab.path.join(FOLDER_FILE), &text, None)?;
                self.synced.insert(tab.path.clone(), text);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn is_unsynced(&self, tab: &TabConfig) -> bool {
        let text = FolderFile::of(tab).to_text().ok();
        text.is_none() || self.synced.get(&tab.path) != text.as_ref()
    }
}

/// Whether `path` is a folder file, or one of the files it's written or backed up as.
pub fn is_folder_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(FOLDER_FILE))
}

fn read_if_exists(path: &Path) -> Result<Option<String>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn back_up_corrupt(path: &Path, source: toml::de::Error) -> ConfigError {
    let backup = with_suffix(path, ".bak");
    // Don't follow a pre-existing `.bak` symlink.
    let _ = fs::remove_file(&backup);
    if let Err(error) = fs::copy(path, &backup) {
        return ConfigError::Write {
            path: backup,
            source: error,
        };
    }
    ConfigError::Corrupt {
        path: path.to_owned(),
        backup,
        source: Box::new(source),
    }
}

/// Writes `text` to a fresh temporary file next to `path` (a random name, so no symlink can sit
/// on it; it starts like a folder file, so [`is_folder_file`] ignores it) and renames it over
/// `path`. `mode` is the Unix permission of the result, if it must
/// not be the default.
fn write_atomically(path: &Path, text: &str, mode: Option<u32>) -> Result<(), ConfigError> {
    use std::io::Write;

    let write_error = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let mut temp = tempfile::Builder::new()
        .prefix(".soundboars-")
        .tempfile_in(dir.unwrap_or_else(|| Path::new(".")))
        .map_err(write_error)?;
    if let Some(mode) = mode {
        set_mode(temp.path(), mode);
    }
    temp.write_all(text.as_bytes()).map_err(write_error)?;
    temp.persist(path)
        .map_err(|error| write_error(error.error))?;
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        tracing::warn!("could not set permissions of {}: {error}", path.display());
    }
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}
