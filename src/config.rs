//! The config: settings, the remembered target app, the tabs and per-sound metadata. It's saved
//! in `$XDG_CONFIG_HOME/soundboars/config.toml` (on macOS
//! `~/Library/Application Support/me.maxjoehnk.soundboars/config.toml`) and, for each tab, in a file in its folder
//! ([`files`]). Every struct uses `#[serde(default)]`, so files written by older or newer
//! versions load: missing fields get defaults, unknown fields are ignored.

pub mod files;
mod store;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::audio::{RecordingApp, Retrigger, Trim};
use crate::color::{self, TileColor};
use crate::hotkeys::{self, BackendKind, Hotkey};
use crate::import::{self, BrowserCookies};
use crate::midi::{MidiBinding, MidiDevice};

pub use files::FOLDER_FILE;
pub use store::{ConfigError, ConfigStore, is_folder_file};

/// Overrides where the config file lives (e.g. for tests).
pub const CONFIG_PATH_ENV: &str = "SOUNDBOARS_CONFIG";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    /// How sounds get into the call.
    pub injection: Injection,
    pub settings: Settings,
    /// The app sounds are injected into with [`Injection::App`]; relinked whenever it
    /// (re)appears.
    pub target: Option<SavedTarget>,
    /// In display order.
    pub tabs: Vec<TabConfig>,
    /// This device, whose play log is written; `None` until the app first started.
    pub device: Option<DeviceConfig>,
}

/// Which device this is, in `config.toml` (never synced): it names the device's play log.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    /// 8 lowercase hex digits.
    pub id: String,
    /// The host the id was made on.
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub call_volume: f32,
    pub local_volume: f32,
    pub local_enabled: bool,
    pub retrigger: Retrigger,
    pub theme: Theme,
    /// `None` picks the default for the session ([`BackendKind::default_for_session`]).
    pub hotkey_backend: Option<BackendKind>,
    #[serde(deserialize_with = "hotkeys::hotkey::deserialize_lenient")]
    pub stop_all_hotkey: Option<Hotkey>,
    /// The MIDI ports to listen to.
    pub midi_input: MidiDevice,
    /// Stops all sounds.
    pub midi_stop_all: Option<MidiBinding>,
    /// The browser whose cookies URL imports use (e.g. for age-restricted videos).
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "import::cookies::deserialize_lenient"
    )]
    pub cookies_from_browser: Option<BrowserCookies>,
    /// How the board groups a tab's sounds by category.
    pub board_layout: BoardLayout,
    /// Whether the board shows sounds as tiles or as a list.
    pub board_display: BoardDisplay,
    /// The order of the clips within each category.
    pub board_order: BoardOrder,
    /// Tiles and list rows show how often their clip was played.
    pub show_play_counts: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            call_volume: 1.0,
            local_volume: 1.0,
            local_enabled: true,
            retrigger: Retrigger::default(),
            theme: Theme::default(),
            hotkey_backend: None,
            stop_all_hotkey: None,
            midi_input: MidiDevice::default(),
            midi_stop_all: None,
            cookies_from_browser: None,
            board_layout: BoardLayout::default(),
            board_display: BoardDisplay::default(),
            board_order: BoardOrder::default(),
            show_play_counts: false,
        }
    }
}

/// How the board groups a tab's sounds by category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BoardLayout {
    /// One collapsible section per category, below each other.
    #[default]
    Sections,
    /// The categories in a pane on the left, the selected one's sounds on the right.
    TwoPanes,
}

/// The order of the clips within each category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BoardOrder {
    /// As dragged ([`TabConfig::order`]).
    #[default]
    Manual,
    /// By shown name, ignoring case.
    Name,
    /// Most played first, then by name.
    Plays,
}

/// How the board shows sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BoardDisplay {
    #[default]
    Tiles,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// How sounds get into the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Injection {
    /// Through the virtual microphone "SoundBoars Microphone", which also carries the user's real
    /// microphone; call apps use it as their input device.
    #[default]
    VirtualMic,
    /// Straight into the recording stream of [`Config::target`].
    App,
}

/// Identifies a target across restarts (a PipeWire node id changes every time; CoreAudio has a
/// stable device id).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTarget {
    /// Linux: `application.process.binary`; macOS: the CoreAudio device id.
    pub process_binary: Option<String>,
    /// Linux: `application.name`; macOS: the output device's name.
    pub app_name: String,
}

impl SavedTarget {
    pub fn of(app: &RecordingApp) -> Self {
        Self {
            process_binary: app.process_binary.clone(),
            app_name: app.app_name.clone(),
        }
    }

    pub fn matches(&self, app: &RecordingApp) -> bool {
        self.app_name == app.app_name && self.process_binary == app.process_binary
    }
}

/// A tab: a folder whose audio files are the tab's sounds. Its sounds, order and categories are
/// saved in the folder ([`files::FolderFile`]), the collapsed sections on this device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabConfig {
    pub path: PathBuf,
    /// Keyed by the sound's path relative to [`Self::path`] (with `/` separators).
    pub sounds: BTreeMap<String, SoundConfig>,
    /// The order of the tiles, as dragged; empty sorts them by file name. Clips that aren't listed
    /// follow in that order. Entries of files that are gone are kept (they may come back).
    pub order: Vec<ClipKey>,
    /// The tab's categories in display order; sounds name theirs in [`SoundConfig::category`].
    pub categories: Vec<CategoryConfig>,
    /// The section of the sounds without a category is collapsed.
    pub uncategorized_collapsed: bool,
}

/// A category of a tab's sounds: a collapsible section on the board.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CategoryConfig {
    /// Not blank and unique in its tab.
    pub name: String,
    #[serde(skip_serializing_if = "is_false")]
    pub collapsed: bool,
}

impl CategoryConfig {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            collapsed: false,
        }
    }
}

/// A tab's categories without blank names and repeated names (with a warning, instead of
/// rejecting the file).
fn deserialize_categories<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<CategoryConfig>, D::Error> {
    let mut names = std::collections::HashSet::new();
    let categories = Vec::<CategoryConfig>::deserialize(deserializer)?;
    Ok(categories
        .into_iter()
        .filter(|category| {
            let valid = !category.name.trim().is_empty() && names.insert(category.name.clone());
            if !valid {
                tracing::warn!(
                    "ignoring a category in the config: its name {:?} is blank or repeated",
                    category.name
                );
            }
            valid
        })
        .collect())
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl TabConfig {
    /// An empty tab for `path`.
    pub fn for_folder(path: PathBuf) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// The name to show: the folder's.
    pub fn display_name(&self) -> String {
        folder_name(&self.path)
    }
}

/// A clip in a tab's [`TabConfig::order`]: the sound's key in [`TabConfig::sounds`] and the clip id
/// (0 for the file's own clip). Written as the key, plus `#<id>` for more clips:
/// `"Airhorn.wav"`, `"Airhorn.wav#2"`. Keys end with an audio file extension, so a `#<digits>`
/// suffix is never part of one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClipKey {
    pub file: String,
    pub clip: u32,
}

impl ClipKey {
    pub fn new(file: impl Into<String>, clip: u32) -> Self {
        Self {
            file: file.into(),
            clip,
        }
    }
}

impl std::fmt::Display for ClipKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.clip {
            0 => f.write_str(&self.file),
            clip => write!(f, "{}#{clip}", self.file),
        }
    }
}

impl From<&str> for ClipKey {
    fn from(text: &str) -> Self {
        let numbered = text
            .rsplit_once('#')
            .and_then(|(file, clip)| Some((file, clip.parse().ok()?)));
        match numbered {
            Some((file, clip)) => Self::new(file, clip),
            None => Self::new(text, 0),
        }
    }
}

impl Serialize for ClipKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ClipKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from(String::deserialize(deserializer)?.as_str()))
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundConfig {
    /// The name shown instead of the file name; the file itself is never renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The sound's own volume; `1.0` plays it as it is.
    pub volume: f32,
    /// The measured auto level of the clip's trimmed range, rounded to 0.1 dB; `None` until
    /// measured, and for clips adjusted by hand before auto leveling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_gain_db: Option<f32>,
    #[serde(skip_serializing_if = "is_zero")]
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "hotkeys::hotkey::deserialize_lenient"
    )]
    pub hotkey: Option<Hotkey>,
    /// The global shortcut's id (a slug of the file name, unique in the config); set while the
    /// sound has a global shortcut. Users bind it in their compositor's config, so it never
    /// changes once assigned.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_shortcut_id"
    )]
    pub shortcut_id: Option<String>,
    pub midi: Option<MidiBinding>,
    /// The tile's color; `None` is the theme's button color.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "color::deserialize_lenient"
    )]
    pub color: Option<TileColor>,
    /// The category of the tab the clip is shown in ([`TabConfig::categories`]); `None`, or a
    /// name the tab has no category of, is "Uncategorized".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// More clips of the same file, e.g. other parts of it, each a tile of its own. The fields
    /// above are the file's own clip (id 0).
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_clips"
    )]
    pub clips: Vec<ClipConfig>,
    /// The file's own clip was deleted while it had more clips: the file stays for them, but its
    /// own clip isn't on the board. Clips never take another clip's id, so their plays stay theirs.
    #[serde(skip_serializing_if = "is_false")]
    pub own_clip_deleted: bool,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            name: None,
            volume: 1.0,
            auto_gain_db: None,
            start_ms: 0,
            end_ms: None,
            hotkey: None,
            shortcut_id: None,
            midi: None,
            color: None,
            category: None,
            clips: Vec::new(),
            own_clip_deleted: false,
        }
    }
}

/// Where a clip stands with auto leveling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LevelState {
    /// Measured: plays at its volume times the gain (in dB).
    Leveled(f32),
    /// Untouched and not measured yet.
    Pending,
    /// Adjusted by hand before auto leveling: plays at its volume only.
    Legacy,
}

/// Rounds a gain to 0.1 dB, the precision it is stored with.
pub fn round_gain(gain_db: f32) -> f32 {
    (gain_db * 10.0).round() / 10.0
}

impl SoundConfig {
    /// Without a gain, a volume of exactly `1.0` (the default; the slider writes percent / 100)
    /// is pending, any other volume was set by hand before auto leveling.
    pub fn level_state(&self) -> LevelState {
        match self.auto_gain_db {
            Some(gain_db) => LevelState::Leveled(gain_db),
            None if self.volume == 1.0 => LevelState::Pending,
            None => LevelState::Legacy,
        }
    }

    /// The volume to play: the volume times the auto gain when leveled, else the volume.
    pub fn level_volume(&self) -> f32 {
        match self.level_state() {
            LevelState::Leveled(gain_db) => self.volume * 10f32.powf(gain_db / 20.0),
            LevelState::Pending | LevelState::Legacy => self.volume,
        }
    }

    /// The part of the file to play, or `None` for all of it.
    pub fn trim(&self) -> Option<Trim> {
        (self.start_ms > 0 || self.end_ms.is_some()).then_some(Trim {
            start_ms: self.start_ms,
            end_ms: self.end_ms,
        })
    }

    /// How long the trimmed part of a sound of `length` is.
    pub fn trimmed_length(&self, length: Duration) -> Duration {
        let end = self
            .end_ms
            .map_or(length, Duration::from_millis)
            .min(length);
        end.saturating_sub(Duration::from_millis(self.start_ms))
    }

    /// The file's clips with their ids: its own (0, `self`) unless it was deleted, then
    /// [`Self::clips`] in the order they were added (their ids are random).
    pub fn with_clips(&self) -> impl Iterator<Item = (u32, &SoundConfig)> {
        let extra = self.clips.iter().map(|clip| (clip.id, &clip.config));
        // A file is never without a clip on the board, e.g. after its clips were edited away by hand.
        let own_shown = !self.own_clip_deleted || self.clips.is_empty();
        let own = own_shown.then_some((0, self));
        own.into_iter().chain(extra)
    }

    /// Where the clip with this id is among the file's clips (0 if it has none such).
    pub fn clip_position(&self, id: u32) -> usize {
        (self.with_clips().position(|(clip, _)| clip == id)).unwrap_or_default()
    }

    /// The clip with this id: `self` for 0.
    pub fn clip(&self, id: u32) -> Option<&SoundConfig> {
        self.with_clips()
            .find(|&(clip, _)| clip == id)
            .map(|(_, config)| config)
    }

    /// The clip with this id to change: `self` for 0, which is also the file's entry when its own
    /// clip was deleted.
    pub fn clip_mut(&mut self, id: u32) -> Option<&mut SoundConfig> {
        if id == 0 {
            return Some(self);
        }
        let clip = self.clips.iter_mut().find(|clip| clip.id == id)?;
        Some(&mut clip.config)
    }

    /// The id for a new clip: the first number from `random` that no clip of the file has, so
    /// a deleted clip's id (and with it its plays) never comes back.
    pub fn next_clip_id(&self, mut random: impl FnMut() -> u32) -> u32 {
        loop {
            let id = random();
            if id != 0 && self.clips.iter().all(|clip| clip.id != id) {
                return id;
            }
        }
    }
}

/// Another clip of a sound's file ([`SoundConfig::clips`]): its own name, trim, volume and
/// triggers. The file itself is shared, never copied.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipConfig {
    /// At least 1 (0 is the file's own clip) and unique among the file's clips.
    pub id: u32,
    /// Its own [`SoundConfig::clips`] are meaningless and never kept.
    #[serde(flatten)]
    pub config: SoundConfig,
}

/// The extra clips of a sound, without their meaningless nested clips and without clips whose id
/// is 0 or taken (with a warning, instead of rejecting the file).
fn deserialize_clips<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ClipConfig>, D::Error> {
    let mut ids = std::collections::HashSet::new();
    let clips = Vec::<ClipConfig>::deserialize(deserializer)?;
    Ok(clips
        .into_iter()
        .filter(|clip| {
            let valid = clip.id > 0 && ids.insert(clip.id);
            if !valid {
                tracing::warn!(
                    "ignoring a clip in the config: its id {} is invalid",
                    clip.id
                );
            }
            valid
        })
        .map(|mut clip| {
            clip.config.clips.clear();
            clip.config.own_clip_deleted = false;
            clip
        })
        .collect())
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Only the ids generated by `app::hotkeys` are accepted; a tampered config must not be able to
/// inject Lua into the Hyprland bind hint.
fn deserialize_shortcut_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let id = Option::<String>::deserialize(deserializer)?;
    Ok(id.filter(|id| {
        let valid = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            tracing::warn!("ignoring invalid shortcut id {id:?}");
        }
        valid
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::files::ConfigFile;
    use super::*;
    use crate::import::Browser;
    use crate::midi::MidiControl;

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ConfigStore::new(dir.path().join("sub/config.toml"));
        (dir, store)
    }

    /// Parses `config.toml`'s text into the config it stands for (without folder files).
    fn parse(text: &str) -> Config {
        let file: ConfigFile = toml::from_str(text).expect("valid");
        Config {
            injection: file.injection,
            settings: file.settings,
            target: file.target,
            tabs: file
                .tabs
                .into_iter()
                .map(|tab| tab.into_tab(None))
                .collect(),
            device: file.device,
        }
    }

    /// Saves `config` with a store that has read its folders, so it writes their folder files.
    fn save(store: &mut ConfigStore, config: &Config) {
        for tab in &config.tabs {
            store.load_tab(tab.path.clone());
        }
        let errors = store.save(config);
        assert!(errors.is_empty(), "{errors:?}");
    }

    fn folder_text(tab: &TabConfig) -> String {
        fs::read_to_string(tab.path.join(FOLDER_FILE)).expect("a folder file")
    }

    #[test]
    fn the_board_order_is_saved() {
        let config = parse("[settings]\nboard_order = \"plays\"\n");
        assert_eq!(config.settings.board_order, BoardOrder::Plays);
        assert_eq!(Settings::default().board_order, BoardOrder::Manual);
    }

    #[test]
    fn the_device_is_saved_in_config_toml() {
        let (dir, mut store) = store();
        let mut config = sample(dir.path());
        config.device = Some(DeviceConfig {
            id: "3f9a1c7e".to_owned(),
            host: "desktop".to_owned(),
        });
        assert!(store.save(&config).is_empty());
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(
            text.contains("[device]\nid = \"3f9a1c7e\"\nhost = \"desktop\""),
            "{text}"
        );
        assert_eq!(ConfigStore::new(store.path().to_owned()).load().0, config);
    }

    #[cfg(unix)]
    #[test]
    fn config_files_and_directories_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, mut store) = store();
        assert!(store.save(&Config::default()).is_empty());
        let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode(store.path()), 0o600);
        assert_eq!(mode(store.path().parent().expect("parent")), 0o700);
    }

    #[test]
    fn invalid_shortcut_ids_are_dropped() {
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(default, deserialize_with = "deserialize_shortcut_id")]
            id: Option<String>,
        }
        let valid: Wrapper = toml::from_str(r#"id = "play-airhorn""#).expect("valid");
        assert_eq!(valid.id.as_deref(), Some("play-airhorn"));
        let invalid: Wrapper =
            toml::from_str(r#"id = 'x")) os.execute("rm") --'"#).expect("valid toml");
        assert_eq!(invalid.id, None);
    }

    #[test]
    fn trimmed_length_is_clamped_to_the_sound() {
        let length = Duration::from_millis(1_000);
        let trimmed = |start_ms, end_ms| {
            let meta = SoundConfig {
                start_ms,
                end_ms,
                ..SoundConfig::default()
            };
            meta.trimmed_length(length).as_millis()
        };
        assert_eq!(trimmed(0, None), 1_000);
        assert_eq!(trimmed(250, Some(750)), 500);
        assert_eq!(trimmed(250, Some(5_000)), 750);
        assert_eq!(trimmed(5_000, None), 0);
    }

    /// A config whose tabs are folders in `dir`.
    fn sample(dir: &Path) -> Config {
        let memes = dir.join("Memes");
        let sfx = dir.join("SFX");
        for folder in [&memes, &sfx] {
            fs::create_dir_all(folder).expect("mkdir");
        }
        let mut tab = TabConfig::for_folder(memes);
        tab.sounds.insert(
            "airhorn.mp3".to_owned(),
            SoundConfig {
                name: Some("Air horn".to_owned()),
                volume: 0.5,
                auto_gain_db: Some(-4.2),
                start_ms: 250,
                end_ms: Some(1500),
                hotkey: "Ctrl+Shift+F13".parse().ok(),
                shortcut_id: Some("play-airhorn".to_owned()),
                midi: Some(MidiBinding {
                    port: Some("MPD218:MPD218 MIDI 1".to_owned()),
                    channel: 10,
                    control: MidiControl::Note(36),
                }),
                color: "red".parse().ok(),
                category: Some("Reactions".to_owned()),
                clips: vec![ClipConfig {
                    id: 2,
                    config: SoundConfig {
                        name: Some("Air horn (end)".to_owned()),
                        volume: 0.75,
                        auto_gain_db: None,
                        start_ms: 1500,
                        end_ms: None,
                        hotkey: "Ctrl+F14".parse().ok(),
                        shortcut_id: Some("play-airhorn-2".to_owned()),
                        midi: Some(MidiBinding {
                            port: None,
                            channel: 10,
                            control: MidiControl::Note(37),
                        }),
                        color: Some(TileColor::Custom([255, 136, 0])),
                        category: None,
                        clips: Vec::new(),
                        own_clip_deleted: false,
                    },
                }],
                own_clip_deleted: false,
            },
        );
        tab.order = vec![
            ClipKey::new("airhorn.mp3", 2),
            ClipKey::new("gone#1.wav", 0),
            ClipKey::new("airhorn.mp3", 0),
        ];
        tab.categories = vec![
            CategoryConfig::new("Reactions"),
            CategoryConfig {
                name: "Music".to_owned(),
                collapsed: true,
            },
        ];
        tab.uncategorized_collapsed = true;
        Config {
            injection: Injection::App,
            settings: Settings {
                call_volume: 0.8,
                local_volume: 0.25,
                local_enabled: false,
                retrigger: Retrigger::Restart,
                theme: Theme::Light,
                hotkey_backend: Some(BackendKind::X11),
                stop_all_hotkey: "Ctrl+Pause".parse().ok(),
                midi_input: MidiDevice::Port("MPD218:MPD218 MIDI 1".to_owned()),
                midi_stop_all: Some(MidiBinding {
                    port: None,
                    channel: 1,
                    control: MidiControl::ControlChange(20),
                }),
                cookies_from_browser: Some(BrowserCookies::new(
                    Browser::Firefox,
                    Some("~/.librewolf/abc.default".to_owned()),
                )),
                board_layout: BoardLayout::TwoPanes,
                board_display: BoardDisplay::List,
                board_order: BoardOrder::Plays,
                show_play_counts: true,
            },
            target: Some(SavedTarget {
                process_binary: Some("Discord".to_owned()),
                app_name: "WEBRTC VoiceEngine".to_owned(),
            }),
            tabs: vec![tab, TabConfig::for_folder(sfx)],
            device: None,
        }
    }

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let (_dir, mut store) = store();
        let (config, errors) = store.load();
        assert_eq!(config, Config::default());
        assert!(errors.is_empty());
        assert_eq!(config.settings.call_volume, 1.0);
        assert!(config.settings.local_enabled);
    }

    #[test]
    fn saved_configs_load_unchanged() {
        let (dir, mut store) = store();
        let sample = sample(dir.path());
        save(&mut store, &sample);
        let (config, errors) = ConfigStore::new(store.path().to_owned()).load();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config, sample);
        assert!(!store.path().with_extension("toml.tmp").exists());
        let folder = &sample.tabs[0].path;
        assert!(!folder.join(".soundboars.toml.tmp").exists());
        assert!(
            !sample.tabs[1].path.join(FOLDER_FILE).exists(),
            "nothing to save"
        );
    }

    #[test]
    fn the_files_are_readable_toml() {
        let (dir, mut store) = store();
        let sample = sample(dir.path());
        save(&mut store, &sample);
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(text.contains("retrigger = \"restart\""), "{text}");
        assert!(text.contains("theme = \"light\""), "{text}");
        assert!(text.contains("call_volume = 0.8"), "{text}");
        assert!(text.contains("hotkey_backend = \"x11\""), "{text}");
        assert!(text.contains("injection = \"app\""), "{text}");
        assert!(
            text.contains(
                "[settings.cookies_from_browser]\nbrowser = \"firefox\"\n\
                 profile = \"~/.librewolf/abc.default\"\n"
            ),
            "{text}"
        );
        assert!(text.contains("board_layout = \"two-panes\""), "{text}");
        assert!(text.contains("board_display = \"list\""), "{text}");
        assert!(text.contains("collapsed = [\"Music\"]"), "{text}");
        assert!(text.contains("uncategorized_collapsed = true"), "{text}");
        assert!(
            !text.contains("airhorn"),
            "the sounds are in the folder: {text}"
        );
        assert!(!text.contains("\nname ="), "no tab names: {text}");

        let text = folder_text(&sample.tabs[0]);
        assert!(text.contains("[sounds.\"airhorn.mp3\"]"), "{text}");
        assert!(text.contains("hotkey = \"Ctrl+Shift+F13\""), "{text}");
        assert!(text.contains("shortcut_id = \"play-airhorn\""), "{text}");
        assert!(text.contains("note = 36"), "{text}");
        assert!(text.contains("[[sounds.\"airhorn.mp3\".clips]]"), "{text}");
        assert!(text.contains("id = 2"), "{text}");
        assert!(text.contains("name = \"Air horn (end)\""), "{text}");
        assert!(text.contains("color = \"red\""), "{text}");
        assert!(text.contains("color = \"#ff8800\""), "{text}");
        let order =
            "order = [\n    \"airhorn.mp3#2\",\n    \"gone#1.wav\",\n    \"airhorn.mp3\",\n]";
        assert!(text.contains(order), "{text}");
        assert!(text.contains("category = \"Reactions\""), "{text}");
        assert!(
            text.contains("categories = [\n    \"Reactions\",\n    \"Music\",\n]"),
            "{text}"
        );
        assert!(!text.contains("collapsed"), "{text}");
    }

    #[test]
    fn a_folder_that_cant_be_written_keeps_its_sounds_in_the_config_file() {
        let (dir, mut store) = store();
        let mut config = sample(dir.path());
        let folder = dir.path().join("Not mounted");
        config.tabs[0].path = folder.clone();

        let errors = store.save(&config);

        assert!(
            errors.is_empty(),
            "a missing folder is no error: {errors:?}"
        );
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(text.contains("[tabs.sounds.\"airhorn.mp3\"]"), "{text}");
        assert_eq!(ConfigStore::new(store.path().to_owned()).load().0, config);

        fs::create_dir(&folder).expect("mounted");
        let mut store = ConfigStore::new(store.path().to_owned());
        let (loaded, _) = store.load();
        assert!(store.save(&loaded).is_empty());
        assert!(folder_text(&config.tabs[0]).contains("airhorn"));
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(!text.contains("airhorn"), "{text}");
    }

    #[test]
    fn older_configs_move_their_sounds_into_the_folders() {
        let (dir, mut store) = store();
        let folder = dir.path().join("Memes");
        fs::create_dir_all(&folder).expect("mkdir");
        fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        let text = format!(
            "[[tabs]]\nname = \"Memes\"\npath = {folder:?}\norder = [\"a.wav\"]\n\
             categories = [{{ name = \"A\", collapsed = true }}]\n\
             [tabs.sounds.\"a.wav\"]\nvolume = 0.5\ncategory = \"A\"\n"
        );
        fs::write(store.path(), text).expect("write");

        let (config, errors) = store.load();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(store.has_unsynced(&config));
        assert!(store.save(&config).is_empty());

        assert!(!store.has_unsynced(&config));
        let text = folder_text(&config.tabs[0]);
        assert!(text.contains("[sounds.\"a.wav\"]"), "{text}");
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(!text.contains("a.wav"), "{text}");
        assert!(text.contains("collapsed = [\"A\"]"), "{text}");
        assert_eq!(ConfigStore::new(store.path().to_owned()).load().0, config);
    }

    #[test]
    fn a_new_tab_gets_the_folder_files_sounds() {
        let (dir, mut store) = store();
        let config = sample(dir.path());
        save(&mut store, &config);

        let mut other = ConfigStore::new(dir.path().join("other/config.toml"));
        let (tab, error) = other.load_tab(config.tabs[0].path.clone());

        assert!(error.is_none(), "{error:?}");
        assert_eq!(tab.sounds, config.tabs[0].sounds);
        assert!(
            !tab.categories[1].collapsed,
            "collapsed only on the first device"
        );
    }

    #[test]
    fn folder_files_are_reloaded_only_when_someone_else_changed_them() {
        let (dir, mut store) = store();
        let mut config = sample(dir.path());
        save(&mut store, &config);
        let folder = config.tabs[0].path.clone();
        assert_eq!(store.reload_folder(&folder).expect("readable"), None);

        let mut elsewhere = ConfigStore::new(dir.path().join("other/config.toml"));
        let (mut changed, _) = elsewhere.load_tab(folder.clone());
        changed.sounds.clear();
        let changed_config = Config {
            tabs: vec![changed],
            ..Config::default()
        };
        save(&mut elsewhere, &changed_config);

        let reloaded = store.reload_folder(&folder).expect("readable");
        assert_eq!(reloaded.map(|folder| folder.sounds.len()), Some(0));
        assert_eq!(store.reload_folder(&folder).expect("readable"), None);

        // A save that didn't change this folder doesn't write it.
        let before = folder_text(&config.tabs[0]);
        config.tabs[0].sounds.clear();
        config.settings.call_volume = 0.1;
        assert!(store.save(&config).is_empty());
        assert_eq!(folder_text(&config.tabs[0]), before);
    }

    #[test]
    fn an_invalid_folder_file_is_backed_up() {
        let (dir, mut store) = store();
        let config = sample(dir.path());
        save(&mut store, &config);
        let folder = config.tabs[0].path.clone();
        fs::write(folder.join(FOLDER_FILE), "sounds = [nope").expect("write");

        assert!(matches!(
            store.reload_folder(&folder),
            Err(ConfigError::Invalid { .. })
        ));
        let (loaded, errors) = ConfigStore::new(store.path().to_owned()).load();

        assert!(
            matches!(errors[..], [ConfigError::Corrupt { .. }]),
            "{errors:?}"
        );
        assert!(loaded.tabs[0].sounds.is_empty());
        let backup = folder.join(".soundboars.toml.bak");
        assert_eq!(
            fs::read_to_string(backup).expect("backup"),
            "sounds = [nope"
        );
    }

    #[test]
    fn folder_files_and_their_temporary_files_are_recognized() {
        assert!(is_folder_file(Path::new("/a/.soundboars.toml")));
        assert!(is_folder_file(Path::new("/a/.soundboars.toml.tmp")));
        assert!(!is_folder_file(Path::new("/a/soundboars.toml")));
        assert!(!is_folder_file(Path::new("/a/b.wav")));
    }

    #[test]
    fn the_old_single_file_format_still_reads() {
        let text = r#"
            injection = "app"
            [[tabs]]
            path = "/sounds"
            [tabs.sounds."airhorn.mp3"]
            hotkey = "Ctrl+Shift+F13"
        "#;
        let config = parse(text);
        let sound = &config.tabs[0].sounds["airhorn.mp3"];
        assert_eq!(sound.hotkey, "Ctrl+Shift+F13".parse().ok());
        assert_eq!(config.injection, Injection::App);
    }

    #[test]
    fn blank_and_repeated_categories_are_ignored() {
        let text = r#"
            [[tabs]]
            path = "/sounds"
            categories = [{ name = "A" }, { name = " " }, { name = "A", collapsed = true }, { name = "B" }]
        "#;
        let config = parse(text);
        let names: Vec<&str> = (config.tabs[0].categories.iter())
            .map(|category| category.name.as_str())
            .collect();
        assert_eq!(names, ["A", "B"]);
        assert!(
            !config.tabs[0].categories[0].collapsed,
            "the first one counts"
        );
        assert_eq!(config.settings.board_layout, BoardLayout::Sections);
        assert_eq!(config.settings.board_display, BoardDisplay::Tiles);
    }

    #[test]
    fn clip_keys_read_their_clip_id_from_a_numeric_suffix() {
        assert_eq!(ClipKey::from("a.wav"), ClipKey::new("a.wav", 0));
        assert_eq!(ClipKey::from("a.wav#3"), ClipKey::new("a.wav", 3));
        assert_eq!(ClipKey::from("a#b.wav"), ClipKey::new("a#b.wav", 0));
        assert_eq!(ClipKey::from("a.wav#x"), ClipKey::new("a.wav#x", 0));
        for key in [ClipKey::new("a#1.wav", 0), ClipKey::new("a.wav", 7)] {
            assert_eq!(ClipKey::from(key.to_string().as_str()), key);
        }
    }

    #[test]
    fn cookies_from_browser_are_optional_and_lenient() {
        let (_dir, mut store) = store();
        assert!(store.save(&Config::default()).is_empty());
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(!text.contains("cookies_from_browser"), "{text}");

        let read = |text: &str| parse(text).settings.cookies_from_browser;
        let chrome = "[settings.cookies_from_browser]\nbrowser = \"chrome\"\nprofile = \"\"";
        assert_eq!(
            read(chrome),
            Some(BrowserCookies::new(Browser::Chrome, None))
        );
        let unknown = "[settings]\ntheme = \"light\"\n\
                       [settings.cookies_from_browser]\nbrowser = \"netscape\"";
        let config = parse(unknown);
        assert_eq!(config.settings.cookies_from_browser, None);
        assert_eq!(config.settings.theme, Theme::Light);
    }

    #[test]
    fn invalid_colors_are_dropped_instead_of_rejecting_the_file() {
        let text = r#"
            [[tabs]]
            path = "/sounds"
            [tabs.sounds."a.wav"]
            color = "chartreuse-ish"
            volume = 0.5
        "#;
        let config = parse(text);
        let sound = &config.tabs[0].sounds["a.wav"];
        assert_eq!((sound.color, sound.volume), (None, 0.5));
    }

    #[test]
    fn configs_without_clips_load_and_save_unchanged() {
        let (dir, mut store) = store();
        let mut config = sample(dir.path());
        config.tabs[0]
            .sounds
            .get_mut("airhorn.mp3")
            .expect("in the sample")
            .clips
            .clear();
        save(&mut store, &config);
        let text = folder_text(&config.tabs[0]);
        assert!(!text.contains("clips"), "{text}");
        let mut again = ConfigStore::new(store.path().to_owned());
        let (loaded, _) = again.load();
        assert_eq!(loaded, config);
        fs::remove_file(config.tabs[0].path.join(FOLDER_FILE)).expect("remove");
        let mut again = ConfigStore::new(store.path().to_owned());
        let _ = again.load();
        assert!(again.save(&loaded).is_empty());
        assert_eq!(folder_text(&config.tabs[0]), text);
    }

    #[test]
    fn invalid_and_nested_clips_are_ignored() {
        let text = r#"
            [[tabs]]
            path = "/sounds"
            [[tabs.sounds."a.wav".clips]]
            id = 1
            start_ms = 100
            hotkey = "Ctrl+Nope"
            [[tabs.sounds."a.wav".clips.clips]]
            id = 5
            [[tabs.sounds."a.wav".clips]]
            id = 1
            [[tabs.sounds."a.wav".clips]]
            id = 0
            [[tabs.sounds."a.wav".clips]]
            name = "no id"
        "#;
        let config = parse(text);

        let sound = &config.tabs[0].sounds["a.wav"];
        assert_eq!(
            sound.clips,
            [ClipConfig {
                id: 1,
                config: SoundConfig {
                    start_ms: 100,
                    ..SoundConfig::default()
                },
            }]
        );
    }

    #[test]
    fn a_deleted_own_clip_is_no_clip_but_its_entry_stays() {
        let mut sound = SoundConfig {
            own_clip_deleted: true,
            clips: vec![ClipConfig {
                id: 7,
                config: SoundConfig::default(),
            }],
            ..SoundConfig::default()
        };
        let ids: Vec<u32> = sound.with_clips().map(|(id, _)| id).collect();
        assert_eq!(ids, [7]);
        assert_eq!(sound.clip(0), None);
        assert!(sound.clip_mut(0).is_some(), "the file's entry");
        assert!(sound.clip(7).is_some());
        sound.clips.clear();
        assert_eq!(sound.with_clips().count(), 1, "a file always has a clip");
    }

    #[test]
    fn a_deleted_own_clip_is_saved_only_when_set() {
        let text = |sound: &SoundConfig| toml::to_string(sound).expect("serializes");
        let deleted = SoundConfig {
            own_clip_deleted: true,
            ..SoundConfig::default()
        };
        assert!(text(&deleted).contains("own_clip_deleted = true"));
        assert!(!text(&SoundConfig::default()).contains("own_clip_deleted"));
        let loaded: SoundConfig = toml::from_str(&text(&deleted)).expect("parses");
        assert!(loaded.own_clip_deleted);
    }

    #[test]
    fn clips_are_found_by_id_and_new_ids_are_random_and_unused() {
        let mut sound = SoundConfig::default();
        let mut random = [0, 3, 3, 9, 1].into_iter();
        assert_eq!(sound.next_clip_id(|| random.next().unwrap_or(1)), 3);
        for id in [3, 1] {
            sound.clips.push(ClipConfig {
                id,
                config: SoundConfig {
                    start_ms: u64::from(id),
                    ..SoundConfig::default()
                },
            });
        }
        assert_eq!(
            sound.next_clip_id(|| random.next().unwrap_or(1)),
            9,
            "0 and 3 are taken"
        );
        let ids: Vec<u32> = sound.with_clips().map(|(id, _)| id).collect();
        assert_eq!(ids, [0, 3, 1], "in the order they were added");
        assert_eq!(sound.clip(3).map(|clip| clip.start_ms), Some(3));
        assert_eq!(sound.clip(2), None);
        sound.clip_mut(1).expect("exists").volume = 0.5;
        assert_eq!(sound.clips[1].config.volume, 0.5);
        sound.clip_mut(0).expect("the file's own").volume = 0.25;
        assert_eq!(sound.volume, 0.25);
    }

    #[test]
    fn injection_defaults_to_the_virtual_mic_and_keeps_the_target() {
        let (_dir, mut store) = store();
        fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        let text = r#"
            [target]
            process_binary = "Discord"
            app_name = "WEBRTC VoiceEngine"
        "#;
        fs::write(store.path(), text).expect("write");

        let (config, errors) = store.load();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.injection, Injection::VirtualMic);
        assert_eq!(
            config.target.map(|target| target.app_name).as_deref(),
            Some("WEBRTC VoiceEngine")
        );
        let virtual_mic = Config::default();
        assert!(store.save(&virtual_mic).is_empty());
        let text = fs::read_to_string(store.path()).expect("read");
        assert!(text.contains("injection = \"virtual-mic\""), "{text}");
        assert_eq!(store.load().0, virtual_mic);
    }

    #[test]
    fn a_corrupt_file_is_backed_up_and_the_defaults_are_used() {
        let (_dir, mut store) = store();
        fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        fs::write(store.path(), "settings = [this is not toml").expect("write");

        let (config, errors) = store.load();

        assert_eq!(config, Config::default());
        assert!(
            matches!(errors[..], [ConfigError::Corrupt { .. }]),
            "{errors:?}"
        );
        let backup = store.path().with_extension("toml.bak");
        assert_eq!(
            fs::read_to_string(backup).expect("backup"),
            "settings = [this is not toml"
        );
    }

    #[test]
    fn missing_and_unknown_fields_are_tolerated() {
        let text = r#"
            future_top_level = 1
            [settings]
            call_volume = 0.5
            future_setting = "x"
            [[tabs]]
            path = "/sounds"
            [tabs.sounds."a.wav"]
            future_field = "Ctrl+F13"
        "#;
        let config = parse(text);

        assert_eq!(config.settings.call_volume, 0.5);
        assert_eq!(config.settings.local_volume, 1.0);
        assert_eq!(config.tabs[0].path, Path::new("/sounds"));
        assert_eq!(config.tabs[0].sounds["a.wav"], SoundConfig::default());
    }

    #[test]
    fn trim_is_only_set_when_the_sound_is_trimmed() {
        assert_eq!(SoundConfig::default().trim(), None);
        let trimmed = SoundConfig {
            start_ms: 0,
            end_ms: Some(900),
            ..SoundConfig::default()
        };
        assert_eq!(
            trimmed.trim(),
            Some(Trim {
                start_ms: 0,
                end_ms: Some(900)
            })
        );
    }

    #[test]
    fn tabs_are_named_after_their_folder() {
        assert_eq!(
            TabConfig::for_folder("/a/Memes".into()).display_name(),
            "Memes"
        );
    }

    #[test]
    fn saved_targets_match_name_and_binary() {
        let app = RecordingApp {
            node_id: 7,
            app_name: "WEBRTC VoiceEngine".to_owned(),
            process_binary: Some("Discord".to_owned()),
            media_name: None,
            ports: Vec::new(),
        };
        let target = SavedTarget::of(&app);
        assert!(target.matches(&app));
        let other = RecordingApp {
            process_binary: Some("chromium".to_owned()),
            ..app
        };
        assert!(!target.matches(&other));
    }

    fn sound_with(auto_gain_db: Option<f32>, volume: f32) -> SoundConfig {
        SoundConfig {
            auto_gain_db,
            volume,
            ..SoundConfig::default()
        }
    }

    #[test]
    fn old_files_load_without_auto_gain() {
        let sound: SoundConfig = toml::from_str("volume = 0.5").expect("valid");
        assert_eq!(sound.auto_gain_db, None);
        assert_eq!(sound.level_state(), LevelState::Legacy);
    }

    #[test]
    fn auto_gain_round_trips() {
        let text = toml::to_string(&sound_with(Some(-4.2), 1.0)).expect("serializes");
        assert!(text.contains("auto_gain_db = -4.2"), "{text}");
        let back: SoundConfig = toml::from_str(&text).expect("valid");
        assert_eq!(back.auto_gain_db, Some(-4.2));

        let text = toml::to_string(&sound_with(None, 1.0)).expect("serializes");
        assert!(!text.contains("auto_gain_db"), "{text}");
    }

    #[test]
    fn level_states() {
        assert_eq!(sound_with(None, 1.0).level_state(), LevelState::Pending);
        assert_eq!(sound_with(None, 0.8).level_state(), LevelState::Legacy);
        assert_eq!(
            sound_with(Some(3.0), 0.8).level_state(),
            LevelState::Leveled(3.0)
        );
    }

    #[test]
    fn level_volume_applies_the_gain() {
        let leveled = sound_with(Some(-6.0), 1.0).level_volume();
        assert!((leveled - 0.501).abs() < 1e-3, "{leveled}");
        assert_eq!(sound_with(None, 0.8).level_volume(), 0.8);
    }

    #[test]
    fn gains_are_rounded() {
        assert!((round_gain(-4.249) - -4.2).abs() < 1e-6);
        assert!((round_gain(3.25) - 3.3).abs() < 1e-6);
    }
}
