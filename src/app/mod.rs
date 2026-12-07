//! The application: [`App`] owns the state and the services, and runs the frame loop: poll the
//! services, let [`ui`] draw the state and collect [`Action`]s, then apply them. Drawing never
//! changes state or talks to services itself. Hotkeys and MIDI triggers play without frames, on
//! the `triggers` thread ([`Dispatcher`]).

mod categories;
mod category_dialog;
mod clips;
mod colors;
mod delete;
mod hotkeys;
mod level;
mod midi;
mod order;
mod plays;
mod recording;
mod rename;
mod services;
mod sound_editor;
mod state;
mod targets;
mod triggers;
mod ui;
mod url_import;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use eframe::egui;

use crate::audio::decode::probe_duration;
use crate::audio::{EngineEvent, Retrigger, Waveform};
use crate::color::TileColor;
use crate::config::{
    BoardDisplay, BoardLayout, BoardOrder, ConfigStore, Injection, SavedTarget, Settings, Theme,
    is_folder_file,
};
use crate::hotkeys::{BackendKind, Hotkey};
use crate::import::{BrowserCookies, DownloadEvent, Downloader};
use crate::library::durations::DurationProbe;
use crate::library::trash::Trash;
use crate::library::watch::{FolderEvent, FolderWatcher};
use crate::midi::{HOTPLUG_POLL, MidiEvent, MidiInput, MidiService, MidiTrigger};
use crate::plays::device;
use crate::plays::format::{is_log_file, is_plays_file, log_file_name};
use crate::plays::log::{PlayEvent, PlayLog};
use crate::record::{RecordEvent, Recorder};

pub use categories::{Group, Pane};
pub use category_dialog::{CategoryDialog, CategoryDialogAction};
pub use clips::ClipId;
pub use delete::{DeleteAction, DeleteDialog};
pub use hotkeys::STOP_ALL_ID;
pub use level::{LevelAllAction, LevelAllDialog};
pub use midi::{LearnTarget, MidiAction, MidiState};
pub use recording::{RecordAction, RecordDialog, RecordStatus, record_sources};
pub use rename::{Rename, RenameAction};
pub use services::{
    AudioBackend, FolderPicker, HotkeyBackends, Player, SystemFolderPicker, SystemHotkeys,
};
pub use sound_editor::{EditorAction, SoundEditor, WaveformState};
pub use state::{AppState, format_duration};
pub use targets::{NO_APPS_HINT, Targets, VIRTUAL_MIC_HINT, VIRTUAL_MIC_LABEL};
use triggers::{Dispatcher, Trigger};
use ui::{Dialog, View};
pub use url_import::{ImportStatus, UrlImport, UrlImportAction};

/// The app ID of all windows (Wayland app ID, X11 class), and the portal's and `.desktop` file's.
pub const APP_ID: &str = "me.maxjoehnk.soundboars";
/// The window icon.
pub const ICON_PNG: &[u8] = include_bytes!("../../assets/icon-256.png");

/// How often to look for engine and folder events while idle.
const IDLE_POLL: Duration = Duration::from_millis(250);
/// How often to redraw while sounds play (for their progress bars), a waveform is loading or a
/// download runs.
const PLAYING_REPAINT: Duration = Duration::from_millis(50);

/// Something the user did.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Play(ClipId),
    StopAll,
    SelectTab(usize),
    Search(String),
    /// Link to this recording node, or unlink with `None` (both [`Injection::App`]).
    SelectTarget(Option<u32>),
    /// Inject through the virtual microphone ([`Injection::VirtualMic`]).
    SelectVirtualMic,
    /// Retry linking to the remembered target.
    RefreshTargets,
    AddFolder,
    /// Removes the tab; the folder and its files stay.
    RemoveTab(usize),
    ChangeSetting(Setting),
    ShowSettings(bool),
    DismissError(usize),
    /// Opens the "Edit sound" window for this clip.
    EditSound(ClipId),
    /// Opens the "Rename sound" window for this clip.
    RenameSound(ClipId),
    Rename(RenameAction),
    /// Adds a clip of the same file, copying this one's name, volume and trim (not its
    /// triggers), and opens it in the "Edit sound" window to rename and trim it.
    DuplicateClip(ClipId),
    /// Resets a legacy clip's volume to 100 % so it's leveled automatically.
    UseAutoLevel(ClipId),
    /// Opens the "Use auto level" window for this tab.
    AskLevelAll(usize),
    LevelAll(LevelAllAction),
    /// Opens the "Delete sound" window for this clip.
    DeleteClip(ClipId),
    Delete(DeleteAction),
    /// Colors the clip's tile; `None` is the theme's default.
    SetColor(ClipId, Option<TileColor>),
    /// Moves the dragged tile right before (or `after`) the `target` tile of the same tab.
    MoveClip {
        dragged: ClipId,
        target: ClipId,
        after: bool,
    },
    /// Puts the clip into a category of its tab, or none.
    SetCategory(ClipId, Option<String>),
    /// Opens the "New category" window for the clip's tab (else the selected one); the clip, if
    /// any, goes into the new category.
    NewCategory(Option<ClipId>),
    /// Opens the "Rename category" window for this category of the selected tab.
    RenameCategory(String),
    CategoryDialog(CategoryDialogAction),
    /// Removes this category of the selected tab; its sounds become uncategorized.
    DeleteCategory(String),
    /// Moves this category of the selected tab one place up (or down).
    MoveCategory {
        name: String,
        up: bool,
    },
    /// Collapses or expands a section of the selected tab.
    ToggleSection(Group),
    /// Chooses what the two-pane layout shows for the selected tab.
    SelectPane(Pane),
    Editor(EditorAction),
    /// Starts (`true`) or cancels recording the "Stop all" hotkey in the settings.
    RecordStopAllHotkey(bool),
    Midi(MidiAction),
    /// Opens the "Add sound from URL" window.
    OpenUrlImport,
    UrlImport(UrlImportAction),
    /// Opens the "Record sound" window.
    OpenRecorder,
    Record(RecordAction),
}

/// A change to [`Settings`].
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    CallVolume(f32),
    LocalVolume(f32),
    LocalEnabled(bool),
    Retrigger(Retrigger),
    Theme(Theme),
    HotkeyBackend(BackendKind),
    StopAllHotkey(Option<Hotkey>),
    CookiesFromBrowser(Option<BrowserCookies>),
    BoardLayout(BoardLayout),
    BoardDisplay(BoardDisplay),
    BoardOrder(BoardOrder),
    ShowPlayCounts(bool),
}

impl Setting {
    fn write_to(self, settings: &mut Settings) {
        match self {
            Self::CallVolume(volume) => settings.call_volume = volume,
            Self::LocalVolume(volume) => settings.local_volume = volume,
            Self::LocalEnabled(enabled) => settings.local_enabled = enabled,
            Self::Retrigger(retrigger) => settings.retrigger = retrigger,
            Self::Theme(theme) => settings.theme = theme,
            Self::HotkeyBackend(kind) => settings.hotkey_backend = Some(kind),
            Self::StopAllHotkey(hotkey) => settings.stop_all_hotkey = hotkey,
            Self::CookiesFromBrowser(cookies) => settings.cookies_from_browser = cookies,
            Self::BoardLayout(layout) => settings.board_layout = layout,
            Self::BoardDisplay(display) => settings.board_display = display,
            Self::BoardOrder(order) => settings.board_order = order,
            Self::ShowPlayCounts(show) => settings.show_play_counts = show,
        }
    }

    /// Tells the audio engine, if the setting concerns it.
    fn apply_to(&self, audio: &dyn AudioBackend) {
        match *self {
            Self::CallVolume(volume) => audio.set_call_volume(volume),
            Self::LocalVolume(volume) => audio.set_local_volume(volume),
            Self::LocalEnabled(enabled) => audio.set_local_enabled(enabled),
            Self::Retrigger(retrigger) => audio.set_retrigger_policy(retrigger),
            Self::Theme(_)
            | Self::HotkeyBackend(_)
            | Self::StopAllHotkey(_)
            | Self::CookiesFromBrowser(_)
            | Self::BoardLayout(_)
            | Self::BoardDisplay(_)
            | Self::BoardOrder(_)
            | Self::ShowPlayCounts(_) => {}
        }
    }
}

/// Everything the app talks to.
pub struct Services {
    /// The error explains why there's no audio (e.g. PipeWire isn't running).
    pub audio: Result<Box<dyn AudioBackend>, String>,
    pub watcher: Box<dyn FolderWatcher>,
    pub folder_picker: Box<dyn FolderPicker>,
    pub config: ConfigStore,
    pub hotkeys: Box<dyn HotkeyBackends>,
    pub midi: Box<dyn MidiInput>,
    pub downloader: Box<dyn Downloader>,
    pub recorder: Box<dyn Recorder>,
    pub trash: Box<dyn Trash>,
}

pub struct App {
    state: AppState,
    audio: Option<Box<dyn AudioBackend>>,
    watcher: Box<dyn FolderWatcher>,
    folder_picker: Box<dyn FolderPicker>,
    /// `None` if its thread couldn't start.
    midi: Option<MidiService>,
    /// Plays hotkeys and MIDI triggers; `None` if its thread couldn't start.
    triggers: Option<Dispatcher>,
    picked_folders: (mpsc::Sender<PathBuf>, mpsc::Receiver<PathBuf>),
    store: ConfigStore,
    downloader: Box<dyn Downloader>,
    recorder: Box<dyn Recorder>,
    trash: Box<dyn Trash>,
    /// Measures the sounds for their tiles; `None` if its thread couldn't start.
    durations: Option<DurationProbe>,
    /// Counts plays; `None` if its thread couldn't start.
    plays: Option<PlayLog>,
    /// The file name of this device's play logs.
    own_log: String,
    /// The config changed and hasn't been saved yet.
    unsaved: bool,
    applied_theme: Option<Theme>,
    hotkeys: hotkeys::Hotkeys,
}

impl App {
    /// Loads the config, scans and watches the tab folders, applies the settings to the audio
    /// engine and starts handling hotkeys and MIDI. Background threads wake `ctx` when there is
    /// something new to show.
    pub fn new(services: Services, ctx: &egui::Context) -> Self {
        ui::style::apply(ctx);
        let mut store = services.config;
        let (config, config_errors) = store.load();
        // Sounds' settings that aren't in their folder's file yet (e.g. from an older version).
        let mut unsaved = store.has_unsynced(&config);
        let mut state = AppState::new(config);
        let host = device::hostname();
        unsaved |= device::ensure(&mut state.config.device, &host, device::random_bytes);
        let device_id = (state.config.device.as_ref()).map_or_else(String::new, |d| d.id.clone());
        state.url_import_unavailable = services.downloader.unavailable();
        (state.errors).extend(config_errors.iter().map(ToString::to_string));
        let audio = match services.audio {
            Ok(audio) => Some(audio),
            Err(error) => {
                state.audio_available = false;
                state
                    .errors
                    .push(format!("No audio, playback is disabled: {error}"));
                None
            }
        };
        let ctx = ctx.clone();
        let wake = move || ctx.request_repaint();
        let (trigger_tx, trigger_rx) = mpsc::channel();
        let player = audio.as_ref().map(|audio| audio.player());
        let plays = start_play_log(device_id.clone(), wake.clone());
        let logger = plays.as_ref().map(PlayLog::logger);
        let triggers = Dispatcher::start(trigger_rx, player, logger, wake.clone())
            .inspect_err(|error| {
                state
                    .errors
                    .push(format!("Hotkeys and MIDI can't play sounds: {error}"));
            })
            .ok();
        let hotkeys = hotkeys::Hotkeys::new(services.hotkeys, trigger_tx.clone(), wake.clone());
        let mut app = Self {
            state,
            audio,
            watcher: services.watcher,
            folder_picker: services.folder_picker,
            midi: start_midi(services.midi, trigger_tx, wake),
            triggers,
            picked_folders: mpsc::channel(),
            store,
            downloader: services.downloader,
            recorder: services.recorder,
            trash: services.trash,
            durations: start_duration_probe(),
            plays,
            own_log: log_file_name(&device_id),
            unsaved,
            applied_theme: None,
            hotkeys,
        };
        app.watch_tabs();
        app.library_changed();
        app.apply_settings();
        app.start_injection();
        app.sync_hotkeys();
        app.select_midi_input();
        app.sync_triggers();
        for error in &app.state.errors {
            tracing::warn!("{error}");
        }
        app
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Handles everything that happened since the last frame.
    pub fn poll(&mut self) {
        let events = self.audio.as_ref().map(|audio| audio.poll_events());
        for event in events.into_iter().flatten() {
            self.engine_event(event);
        }
        if let Some(audio) = &self.audio {
            self.state.playing = audio.playing();
        }
        for event in self.watcher.poll() {
            self.folder_event(event);
        }
        let midi_events = self.midi.as_ref().map(MidiService::poll);
        for event in midi_events.into_iter().flatten() {
            self.midi_event(event);
        }
        while let Ok(folder) = self.picked_folders.1.try_recv() {
            self.add_tab(folder);
        }
        for error in self.hotkeys.errors() {
            self.show_error(error);
        }
        let learned = self.triggers.as_ref().map(Dispatcher::learned);
        for trigger in learned.into_iter().flatten() {
            self.midi_learned(&trigger);
        }
        for event in self.downloader.poll() {
            self.download_event(event);
        }
        for event in self.recorder.poll() {
            self.record_event(event);
        }
        let play_events = self.plays.as_ref().map(PlayLog::poll);
        for event in play_events.into_iter().flatten() {
            self.play_event(event);
        }
        let measured = self.durations.as_ref().map(DurationProbe::poll);
        for (path, duration) in measured.into_iter().flatten() {
            match duration {
                Ok(duration) => {
                    self.state.durations.insert(path, duration);
                }
                Err(error) => tracing::debug!("no length for {}: {error}", path.display()),
            }
        }
        self.sync_triggers();
    }

    pub fn apply(&mut self, action: Action) {
        match action {
            Action::Play(clip) => self.play(&clip),
            Action::StopAll => self.with_audio(|audio| audio.stop_all()),
            Action::SelectTab(tab) => self.state.select_tab(tab),
            Action::Search(query) => self.state.search = query,
            Action::SelectTarget(node_id) => self.select_target(node_id),
            Action::SelectVirtualMic => self.select_virtual_mic(),
            Action::RefreshTargets => self.relink(),
            Action::AddFolder => self
                .folder_picker
                .pick_folder(self.picked_folders.0.clone()),
            Action::RemoveTab(tab) => self.remove_tab(tab),
            Action::ChangeSetting(setting) => self.change_setting(setting),
            Action::ShowSettings(open) => {
                self.state.settings_open = open;
                if !open {
                    self.state.midi.stop_learning(LearnTarget::StopAll);
                }
            }
            Action::DismissError(index) => {
                if index < self.state.errors.len() {
                    self.state.errors.remove(index);
                }
            }
            Action::EditSound(clip) => self.edit_sound(&clip),
            Action::RenameSound(clip) => self.rename_sound(&clip),
            Action::Rename(action) => self.rename_action(action),
            Action::DuplicateClip(clip) => self.duplicate_clip(&clip),
            Action::UseAutoLevel(clip) => self.unsaved |= self.state.use_auto_level(&clip),
            Action::AskLevelAll(tab) => self.state.level_all = Some(LevelAllDialog { tab }),
            Action::LevelAll(LevelAllAction::Confirm) => self.level_all_confirmed(),
            Action::LevelAll(LevelAllAction::Close) => self.state.level_all = None,
            Action::DeleteClip(clip) => self.state.delete = Some(DeleteDialog { clip }),
            Action::Delete(DeleteAction::Confirm) => self.delete_confirmed(),
            Action::Delete(DeleteAction::Close) => self.state.delete = None,
            Action::SetColor(clip, color) => self.unsaved |= self.state.set_color(&clip, color),
            Action::MoveClip {
                dragged,
                target,
                after,
            } => self.unsaved |= self.state.move_clip(&dragged, &target, after),
            Action::SetCategory(clip, category) => {
                self.unsaved |= self.state.set_category(&clip, category.as_deref());
            }
            Action::NewCategory(assign) => {
                let tab = self.state.tab_of(assign.as_ref());
                let dialog = CategoryDialog::create(tab, assign);
                self.state.category_dialog = Some(dialog);
            }
            Action::RenameCategory(name) => {
                let dialog = CategoryDialog::rename(self.state.tab, name);
                self.state.category_dialog = Some(dialog);
            }
            Action::CategoryDialog(action) => self.category_dialog_action(action),
            Action::DeleteCategory(name) => self.unsaved |= self.state.delete_category(&name),
            Action::MoveCategory { name, up } => {
                self.unsaved |= self.state.move_category(&name, up);
            }
            Action::ToggleSection(group) => self.unsaved |= self.state.toggle_section(&group),
            Action::SelectPane(pane) => self.state.select_pane(pane),
            Action::Editor(action) => self.editor_action(action),
            Action::Midi(action) => self.midi_action(action),
            Action::OpenUrlImport => {
                let tab = self.state.tab;
                self.state
                    .url_import
                    .get_or_insert_with(|| UrlImport::open(tab));
            }
            Action::UrlImport(action) => self.url_import_action(action),
            Action::OpenRecorder => {
                let tab = self.state.tab;
                (self.state.record).get_or_insert_with(|| RecordDialog::open(tab));
            }
            Action::Record(action) => self.record_action(action),
            Action::RecordStopAllHotkey(recording) => self.state.recording_stop_all = recording,
        }
        self.sync_hotkeys();
        self.sync_triggers();
        self.request_levels();
    }

    /// Asks the audio engine to measure the clips whose auto level isn't known (see
    /// [`AppState::level_requests`]).
    fn request_levels(&mut self) {
        if self.audio.is_none() {
            return;
        }
        for (clip, trim) in self.state.level_requests() {
            self.with_audio(|audio| audio.measure_level(&clip.path, clip.clip, trim));
        }
    }

    /// Tells the `triggers` thread what hotkeys and MIDI triggers do now. Cheap enough to do after
    /// every change: it only resolves the bound sounds.
    fn sync_triggers(&self) {
        if let Some(triggers) = &self.triggers {
            triggers.set_table(self.state.trigger_table());
        }
    }

    /// Starts the chosen hotkey backend and registers the config's bindings, if either changed.
    fn sync_hotkeys(&mut self) {
        let kind = self.state.hotkey_backend();
        if let Some(error) = self.hotkeys.sync(kind, &self.state.config) {
            self.show_error(error);
        }
        self.state.hotkey_capabilities = self.hotkeys.capabilities();
    }

    /// Saves the config if it changed, but not while a button is held (e.g. while dragging a
    /// slider), so a drag writes the file once.
    pub fn save_if_idle(&mut self, ctx: &egui::Context) {
        if self.unsaved && !ctx.input(|input| input.pointer.any_down()) {
            self.save();
        }
    }

    fn save(&mut self) {
        self.unsaved = false;
        for error in self.store.save(&self.state.config) {
            // A folder that can't be written fails on every save.
            let message = error.to_string();
            if !self.state.errors.contains(&message) {
                self.show_error(message);
            }
        }
    }

    fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::RecordingApps(apps) => {
                self.state.targets.set_apps(apps);
                self.relink();
            }
            EngineEvent::Microphone(microphone) => self.state.targets.set_microphone(microphone),
            EngineEvent::Sources(sources) => self.state.input_devices = sources,
            EngineEvent::Error(message) => self.show_error(message),
            EngineEvent::DecodeFailed { path, error } => {
                self.show_error(format!("Could not play {}: {error}", path.display()));
            }
            EngineEvent::Started(_) | EngineEvent::Finished { .. } => {}
            EngineEvent::Level {
                path,
                clip,
                trim,
                gain_db,
            } => {
                let clip = ClipId::new(path, clip);
                self.unsaved |= self.state.level_measured(&clip, trim, gain_db);
            }
            EngineEvent::LevelFailed { path, clip, trim } => {
                self.state
                    .level_measure_failed(&ClipId::new(path, clip), trim);
            }
            EngineEvent::Waveform { path, waveform } => self.waveform_loaded(&path, waveform),
        }
    }

    fn url_import_action(&mut self, action: UrlImportAction) {
        let Some(import) = &mut self.state.url_import else {
            return;
        };
        match action {
            UrlImportAction::Download => {
                if let Some((url, folder)) = import.start(&self.state.config.tabs) {
                    let cookies = self.state.config.settings.cookies_from_browser.as_ref();
                    self.downloader.start(&url, &folder, cookies);
                }
            }
            UrlImportAction::Close => {
                self.downloader.cancel();
                self.state.url_import = None;
            }
            _ => import.edit(action),
        }
    }

    fn download_event(&mut self, event: DownloadEvent) {
        let Some(import) = &mut self.state.url_import else {
            return;
        };
        match event {
            DownloadEvent::Progress(stage) => import.status = ImportStatus::Running(stage),
            DownloadEvent::Failed(error) => import.status = ImportStatus::Failed(error),
            DownloadEvent::Done(path) => {
                self.state.url_import = None;
                if let Some(tab) = path.parent().and_then(|dir| self.state.tab_index(dir)) {
                    self.state.select_tab(tab);
                }
                self.edit_sound(&ClipId::file(path));
            }
        }
    }

    fn record_action(&mut self, action: RecordAction) {
        let Some(dialog) = &mut self.state.record else {
            return;
        };
        match action {
            RecordAction::Start => {
                if let Some(path) = dialog.start(&self.state.config.tabs) {
                    self.recorder.start(&dialog.source, &path);
                }
            }
            RecordAction::Stop => {
                if dialog.stop() {
                    self.recorder.stop();
                }
            }
            RecordAction::Close => {
                self.recorder.cancel();
                self.state.record = None;
            }
            _ => dialog.edit(action),
        }
    }

    fn record_event(&mut self, event: RecordEvent) {
        let Some(dialog) = &mut self.state.record else {
            return;
        };
        match event {
            RecordEvent::Progress { level, length } => dialog.progress(level, length),
            RecordEvent::Failed(error) => dialog.status = RecordStatus::Failed(error),
            RecordEvent::Done(path) => {
                self.state.record = None;
                if let Some(tab) = path.parent().and_then(|dir| self.state.tab_index(dir)) {
                    self.state.select_tab(tab);
                }
                self.edit_sound(&ClipId::file(path));
            }
        }
    }

    fn edit_sound(&mut self, clip: &ClipId) {
        let path = &clip.path;
        if self.state.library.find(path).is_none() {
            // E.g. a file that was just downloaded, before the folder watcher reported it.
            self.state.library.changed(path);
            self.library_changed();
        }
        let Some(saved) = self.state.sound_config(clip) else {
            self.show_error(format!("{} is not in any tab", path.display()));
            return;
        };
        self.close_editor();
        let mut editor = SoundEditor::open(clip, &saved, self.state.default_name(clip));
        match &self.audio {
            Some(audio) => audio.load_waveform(path),
            None => editor.waveform_loaded(Err("no audio".to_owned())),
        }
        self.state.editor = Some(editor);
    }

    /// Opens the "Rename sound" window, replacing one open for another clip.
    fn rename_sound(&mut self, clip: &ClipId) {
        match self.state.sound_config(clip) {
            Some(saved) => {
                let default_name = self.state.default_name(clip);
                self.state.rename = Some(Rename::open(clip, &saved, default_name));
            }
            None => self.show_error(format!("{} is not in any tab", clip.path.display())),
        }
    }

    fn rename_action(&mut self, action: RenameAction) {
        let Some(rename) = &mut self.state.rename else {
            return;
        };
        match action {
            RenameAction::Save => {
                let name = rename.saved_name();
                let clip = rename.clip.clone();
                if let Some(config) = self.state.sound_config_mut(&clip) {
                    config.name = name;
                    self.unsaved = true;
                }
                self.state.rename = None;
            }
            RenameAction::Close => self.state.rename = None,
            _ => rename.edit(action),
        }
    }

    /// Adds or renames the category when the name can be used (the dialog stays open otherwise),
    /// and puts the clip that came along into a new one.
    fn category_dialog_action(&mut self, action: CategoryDialogAction) {
        let Some(dialog) = &mut self.state.category_dialog else {
            return;
        };
        match action {
            CategoryDialogAction::Save => {
                let dialog = dialog.clone();
                let saved = match &dialog.renaming {
                    Some(old) => self.state.rename_category(dialog.tab, old, &dialog.name),
                    None => self.state.add_category(dialog.tab, &dialog.name),
                };
                let unchanged = dialog.renaming.as_deref() == Some(dialog.name.trim());
                if !saved && !unchanged {
                    return;
                }
                if let Some(clip) = &dialog.assign {
                    self.state.set_category(clip, Some(dialog.name.trim()));
                }
                self.unsaved |= saved;
                self.state.category_dialog = None;
            }
            CategoryDialogAction::Close => self.state.category_dialog = None,
            _ => dialog.edit(action),
        }
    }

    /// Adds a copy of the clip and opens it in the editor with its name field focused, for
    /// renaming and trimming. The copy stays only if the editor is saved.
    fn duplicate_clip(&mut self, clip: &ClipId) {
        let Some(copy) = self.state.duplicate_clip(clip) else {
            return;
        };
        self.edit_sound(&copy);
        if let Some(editor) = &mut self.state.editor {
            editor.focus_name = true;
            editor.unsaved_copy = true;
        }
    }

    /// Resets every legacy clip of the tab the "Use auto level" window asked about.
    fn level_all_confirmed(&mut self) {
        let Some(LevelAllDialog { tab }) = self.state.level_all.take() else {
            return;
        };
        self.unsaved |= self.state.use_auto_level_for_tab(tab);
    }

    /// Deletes the clip the "Delete sound" window asked about: only the clip if its file has
    /// more, else the file (to the trash) with it.
    fn delete_confirmed(&mut self) {
        let Some(DeleteDialog { clip }) = self.state.delete.take() else {
            return;
        };
        if self.state.deletes_file(&clip) {
            self.delete_file(&clip.path);
        } else {
            let gone = self.state.delete_clip(&clip);
            self.unsaved |= !gone.is_empty();
            self.close_windows_on(|open| gone.contains(open));
        }
    }

    /// Moves the file to the trash and forgets its clips.
    fn delete_file(&mut self, path: &Path) {
        if self.state.library.find(path).is_none() {
            return; // Already gone.
        }
        if let Err(error) = self.trash.trash(path) {
            self.show_error(format!(
                "Could not move {} to the trash: {error}",
                path.display()
            ));
            return;
        }
        self.unsaved |= self.state.forget_file(path);
        self.close_windows_on(|open| open.path == path);
        // Don't wait for the folder watcher.
        self.state.library.changed(path);
        self.library_changed();
    }

    /// Closes the editor and the rename window if they're open on a clip that `gone` matches.
    fn close_windows_on(&mut self, gone: impl Fn(&ClipId) -> bool) {
        if (self.state.rename.as_ref()).is_some_and(|rename| gone(&rename.clip)) {
            self.state.rename = None;
        }
        if (self.state.editor.as_ref()).is_some_and(|editor| gone(&editor.clip)) {
            self.close_editor();
        }
    }

    fn editor_action(&mut self, action: EditorAction) {
        let measured_gain_db =
            (self.state.editor.as_ref()).and_then(|editor| self.state.measured_level(&editor.clip));
        let Some(editor) = &mut self.state.editor else {
            return;
        };
        match action {
            EditorAction::Preview => {
                let request = editor.preview_request(measured_gain_db);
                self.with_audio(|audio| audio.play(request));
            }
            EditorAction::StopPreview => self.with_audio(|audio| audio.stop_preview()),
            EditorAction::Save => self.save_editor(),
            EditorAction::Close => self.close_editor(),
            EditorAction::Hotkey(_) | EditorAction::AddShortcut => {
                editor.apply(action);
                self.assign_shortcut_id();
            }
            _ => editor.apply(action),
        }
    }

    /// Gives the edited sound a global shortcut id if it has none: the one it had when the editor
    /// opened (so removing and adding it again keeps it), else a new one.
    fn assign_shortcut_id(&mut self) {
        let Some(editor) = &self.state.editor else {
            return;
        };
        if editor.shortcut_id.is_some() {
            return;
        }
        let saved = self.state.sound_config(&editor.clip);
        let id = saved
            .and_then(|saved| saved.shortcut_id)
            .unwrap_or_else(|| {
                let file_name = editor.clip.path.file_name().unwrap_or_default();
                hotkeys::unique_shortcut_id(&self.state.config, &file_name.to_string_lossy())
            });
        if let Some(editor) = &mut self.state.editor {
            editor.shortcut_id = Some(id);
        }
    }

    fn waveform_loaded(&mut self, path: &Path, waveform: Result<Waveform, String>) {
        if let Some(editor) = &mut self.state.editor
            && editor.clip.path == path
        {
            editor.waveform_loaded(waveform);
        }
    }

    /// Writes the editor's changes into the config and closes it.
    fn save_editor(&mut self) {
        let Some(editor) = self.state.editor.clone() else {
            return;
        };
        if let Some(config) = self.state.sound_config_mut(&editor.clip) {
            editor.apply_to(config);
            self.unsaved = true;
            if editor.use_auto_level && config.auto_gain_db.is_none() {
                self.state.await_level(&editor.clip);
            }
        }
        if let Some(editor) = &mut self.state.editor {
            // Saved, so the duplicate stays.
            editor.unsaved_copy = false;
        }
        self.close_editor();
    }

    /// Closes the editor, if open, discarding unsaved changes (and a duplicate that was never
    /// saved) and stopping its preview.
    fn close_editor(&mut self) {
        self.state.midi.stop_learning(LearnTarget::Sound);
        let Some(editor) = self.state.editor.take() else {
            return;
        };
        self.with_audio(|audio| audio.stop_preview());
        if editor.unsaved_copy {
            self.state.delete_clip(&editor.clip);
        }
    }

    fn midi_event(&mut self, event: MidiEvent) {
        match event {
            MidiEvent::Ports(ports) => self.state.midi.ports = ports,
            MidiEvent::Connected(ports) => self.state.midi.connected = ports,
            MidiEvent::Error(message) => self.show_error(message),
        }
    }

    /// Learns a trigger the `triggers` thread captured while learning. Ignored if learning was
    /// cancelled since.
    fn midi_learned(&mut self, trigger: &MidiTrigger) {
        match self.state.midi.learn(trigger) {
            Some((LearnTarget::Sound, binding)) => {
                if let Some(editor) = &mut self.state.editor {
                    editor.midi_learned(binding);
                }
            }
            Some((LearnTarget::StopAll, binding)) => {
                self.state.config.settings.midi_stop_all = Some(binding);
                self.unsaved = true;
            }
            None => {}
        }
    }

    fn midi_action(&mut self, action: MidiAction) {
        match action {
            MidiAction::SelectInput(device) => {
                self.state.config.settings.midi_input = device;
                self.select_midi_input();
                self.unsaved = true;
            }
            MidiAction::Learn(target) => self.state.midi.learning = Some(target),
            MidiAction::CancelLearn => self.state.midi.learning = None,
            MidiAction::ClearStopAll => {
                self.state.config.settings.midi_stop_all = None;
                self.unsaved = true;
            }
        }
    }

    /// Tells the MIDI thread which ports to listen to.
    fn select_midi_input(&self) {
        if let Some(midi) = &self.midi {
            midi.select(self.state.config.settings.midi_input.clone());
        }
    }

    fn folder_event(&mut self, event: FolderEvent) {
        if is_folder_file(event.path()) {
            self.folder_file_changed(event.path());
            return;
        }
        if is_plays_file(event.path()) {
            self.play_log_changed(event.path());
            return;
        }
        match event {
            FolderEvent::Listing(path) => {
                self.state.library.changed(&path);
                self.library_changed();
            }
            FolderEvent::Contents(path) => {
                self.state.durations.remove(&path);
                if let Some(durations) = &mut self.durations {
                    durations.forget(&path);
                }
                self.with_audio(|audio| audio.invalidate(&path));
                self.state.forget_levels(&path);
                self.library_changed();
            }
        }
    }

    /// Takes over a tab's folder file when someone else (e.g. a sync tool) changed it.
    fn folder_file_changed(&mut self, path: &Path) {
        let Some(dir) = path.parent() else {
            return;
        };
        let Some(tab) = self.state.tab_index(dir) else {
            return;
        };
        match self.store.reload_folder(dir) {
            Ok(Some(folder)) => {
                tracing::info!("{} changed, reloading it", path.display());
                folder.apply_to(&mut self.state.config.tabs[tab]);
                self.sync_hotkeys();
                self.sync_triggers();
                self.request_levels();
            }
            Ok(None) => {}
            Err(error) => self.show_error(error.to_string()),
        }
    }

    fn play(&mut self, clip: &ClipId) {
        let Some(request) = self.state.play_request(clip) else {
            return;
        };
        let Some(audio) = &self.audio else {
            return;
        };
        audio.play(request);
        if let Some(plays) = &self.plays {
            plays.logger().played(&clip.path, clip.clip);
        }
    }

    fn play_event(&mut self, event: PlayEvent) {
        match event {
            PlayEvent::Hashed { path, hash } => self.state.plays.set_hash(path, hash),
            PlayEvent::Logged { log, record } => self.state.plays.add(log, record),
            PlayEvent::Loaded { log, records } => self.state.plays.replace_log(log, records),
            PlayEvent::Failed(message) => self.show_error(message),
        }
    }

    /// Another device's play log changed (e.g. synced); ours is known already.
    fn play_log_changed(&mut self, path: &Path) {
        let ours = path.file_name().is_some_and(|name| *name == *self.own_log);
        if ours || !is_log_file(path) {
            return;
        }
        if let Some(plays) = &self.plays {
            plays.reload(path);
        }
    }

    /// Sets up the saved injection mode; app targets are linked once their app shows up
    /// ([`Self::relink`]).
    fn start_injection(&mut self) {
        if self.state.config.injection == Injection::VirtualMic {
            self.with_audio(|audio| audio.use_virtual_mic());
        }
    }

    /// Switches to the virtual microphone; the remembered app target stays for switching back.
    fn select_virtual_mic(&mut self) {
        self.state.config.injection = Injection::VirtualMic;
        self.state.targets.set_linked(None);
        self.with_audio(|audio| audio.use_virtual_mic());
        self.unsaved = true;
    }

    fn select_target(&mut self, node_id: Option<u32>) {
        self.state.config.injection = Injection::App;
        let app = node_id.and_then(|id| {
            self.state
                .targets
                .apps()
                .iter()
                .find(|app| app.node_id == id)
        });
        self.state.config.target = app.map(SavedTarget::of);
        match app.map(|app| app.node_id) {
            Some(node_id) => self.link_to(node_id),
            None => {
                self.state.targets.set_linked(None);
                self.with_audio(|audio| audio.unlink());
            }
        }
        self.unsaved = true;
    }

    /// Links to the remembered target if it runs and we aren't linked to it already (only with
    /// [`Injection::App`]).
    fn relink(&mut self) {
        if self.state.config.injection != Injection::App {
            return;
        }
        if let Some(node_id) = self.state.targets.relink(self.state.config.target.as_ref()) {
            tracing::info!("linking to the remembered target (node {node_id})");
            self.link_to(node_id);
        }
    }

    fn link_to(&mut self, node_id: u32) {
        if let Some(audio) = &self.audio {
            audio.link_to(node_id);
            self.state.targets.set_linked(Some(node_id));
        }
    }

    fn add_tab(&mut self, dir: PathBuf) {
        if let Some(tab) = self.state.tab_index(&dir) {
            self.state.select_tab(tab);
            return;
        }
        self.watch(&dir);
        self.state.library.add(dir.clone());
        self.library_changed();
        let (tab, error) = self.store.load_tab(dir);
        if let Some(error) = error {
            self.show_error(error.to_string());
        }
        self.state.config.tabs.push(tab);
        self.state.select_tab(self.state.config.tabs.len() - 1);
        self.unsaved = true;
    }

    fn remove_tab(&mut self, tab: usize) {
        if tab >= self.state.config.tabs.len() {
            return;
        }
        let removed = self.state.config.tabs.remove(tab);
        self.state.library.remove(tab);
        // It names its tab by index.
        self.state.category_dialog = None;
        self.state.level_all = None;
        self.record_tab_removed(tab);
        self.watcher.unwatch(&removed.path);
        self.library_changed();
        self.state.select_tab(self.state.tab);
        self.unsaved = true;
    }

    /// The "Record sound" window names its tab by index: it closes (dropping a recording) with its
    /// tab and follows its tab when one before it goes.
    fn record_tab_removed(&mut self, tab: usize) {
        let Some(dialog) = &mut self.state.record else {
            return;
        };
        match dialog.tab.cmp(&tab) {
            std::cmp::Ordering::Less => {}
            std::cmp::Ordering::Equal => {
                self.recorder.cancel();
                self.state.record = None;
            }
            std::cmp::Ordering::Greater => dialog.tab -= 1,
        }
    }

    fn watch_tabs(&mut self) {
        let dirs: Vec<PathBuf> = self
            .state
            .config
            .tabs
            .iter()
            .map(|tab| tab.path.clone())
            .collect();
        for dir in dirs {
            self.watch(&dir);
        }
    }

    /// Follows a change of the library's sounds: measures the new ones (lengths and auto
    /// levels) and keeps exactly the listed ones decoded, so they play right away.
    fn library_changed(&mut self) {
        self.measure_sounds();
        let sounds = self.state.library.folders().iter().flat_map(|f| &f.sounds);
        let paths: Vec<PathBuf> = sounds.map(|sound| sound.path.clone()).collect();
        if let Some(plays) = &self.plays {
            plays.hash_sounds(paths.clone());
        }
        self.with_audio(|audio| audio.preload(paths));
        self.request_levels();
    }

    /// Starts measuring the sounds whose length isn't known yet (each sound only once).
    fn measure_sounds(&mut self) {
        let Some(durations) = &mut self.durations else {
            return;
        };
        let sounds = self.state.library.folders().iter().flat_map(|f| &f.sounds);
        for sound in sounds {
            durations.request(&sound.path);
        }
    }

    /// Watches the tab folder `dir` and reads its play logs.
    fn watch(&mut self, dir: &Path) {
        if let Some(plays) = &self.plays {
            plays.load(dir);
        }
        if let Err(error) = self.watcher.watch(dir) {
            // The tab shows why the folder can't be read; a missing folder is the usual reason.
            tracing::warn!("could not watch {}: {error}", dir.display());
        }
    }

    fn change_setting(&mut self, setting: Setting) {
        if let Setting::StopAllHotkey(_) = setting {
            self.state.recording_stop_all = false;
        }
        self.with_audio(|audio| setting.apply_to(audio));
        setting.write_to(&mut self.state.config.settings);
        self.unsaved = true;
    }

    /// Sends all settings to the audio engine, e.g. on startup.
    fn apply_settings(&self) {
        let settings = &self.state.config.settings;
        self.with_audio(|audio| {
            audio.set_call_volume(settings.call_volume);
            audio.set_local_volume(settings.local_volume);
            audio.set_local_enabled(settings.local_enabled);
            audio.set_retrigger_policy(settings.retrigger);
        });
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let theme = self.state.config.settings.theme;
        if self.applied_theme != Some(theme) {
            ctx.set_theme(match theme {
                Theme::Dark => egui::Theme::Dark,
                Theme::Light => egui::Theme::Light,
            });
            self.applied_theme = Some(theme);
        }
    }

    fn with_audio(&self, call: impl FnOnce(&dyn AudioBackend)) {
        if let Some(audio) = &self.audio {
            call(audio.as_ref());
        }
    }

    fn show_error(&mut self, message: String) {
        tracing::warn!("{message}");
        self.state.errors.push(message);
    }
}

/// The MIDI thread, sending its triggers to `triggers`; `None` if it couldn't start.
fn start_midi(
    input: Box<dyn MidiInput>,
    triggers: mpsc::Sender<Trigger>,
    wake: impl Fn() + Send + Sync + 'static,
) -> Option<MidiService> {
    let on_trigger = move |trigger| {
        // Fails only when the app is gone.
        let _ = triggers.send(Trigger::Midi(trigger));
    };
    MidiService::start(input, HOTPLUG_POLL, wake, on_trigger)
        .inspect_err(|error| tracing::error!("could not start MIDI: {error}"))
        .ok()
}

fn start_play_log(device_id: String, wake: impl Fn() + Send + 'static) -> Option<PlayLog> {
    PlayLog::start(device_id, wake)
        .inspect_err(|error| tracing::error!("could not start counting plays: {error}"))
        .ok()
}

fn start_duration_probe() -> Option<DurationProbe> {
    DurationProbe::start(probe_duration)
        .inspect_err(|error| tracing::error!("could not start measuring sounds: {error}"))
        .ok()
}

/// The eframe app. The main window and every open dialog are drawn in passes of their own
/// (deferred viewports), each over the shared [`App`]: Wayland compositors don't draw hidden
/// windows, and a dialog drawn as part of the main window would freeze while it's hidden.
pub struct AppWindows(Arc<Mutex<App>>);

impl AppWindows {
    pub fn new(app: App) -> Self {
        Self(Arc::new(Mutex::new(app)))
    }

    /// The app between passes, e.g. for tests that wait for background work.
    pub fn lock(&self) -> MutexGuard<'_, App> {
        lock(&self.0)
    }
}

/// Closes the OS window of the dialog `view` when it was drawn in a pass of its own and isn't open
/// anymore (Save, Cancel, …). The main window would drop it with its next pass, but that may only
/// come much later: Wayland compositors don't let hidden windows draw. Needs our eframe patch
/// (`vendor/README.md`). Embedded dialogs (tests) are drawn in the main window's pass and go away
/// on their own.
fn close_if_gone(ctx: &egui::Context, view: View, open: &[Dialog]) {
    let own_window = ctx.viewport_id() != egui::ViewportId::ROOT;
    if view != View::Main && own_window && !open.iter().any(|dialog| dialog.view == view) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Locks the app for one pass. Passes run one after another on the UI thread; a panic in one
/// leaves the app as usable as it was before.
fn lock(app: &Mutex<App>) -> MutexGuard<'_, App> {
    app.lock().unwrap_or_else(PoisonError::into_inner)
}

impl eframe::App for AppWindows {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Unlocked before showing the dialogs: embedded ones (tests) are drawn right away.
        let dialogs = lock(&self.0).frame(ui, View::Main);
        for dialog in dialogs {
            let app = Arc::clone(&self.0);
            let view = dialog.view;
            dialog.show(ui.ctx(), move |ui| {
                lock(&app).frame(ui, view);
            });
        }
    }
}

impl App {
    /// One pass of the window `view`: takes in what happened in the background, draws the window
    /// and applies what the user did. Returns the open dialogs.
    fn frame(&mut self, ui: &mut egui::Ui, view: View) -> Vec<Dialog> {
        let ctx = ui.ctx().clone();
        self.poll();
        self.apply_theme(&ctx);
        let actions = ui::draw(ui, &self.state, view);
        let changed = !actions.is_empty();
        for action in actions {
            self.apply(action);
        }
        let dialogs = ui::dialogs(&self.state);
        close_if_gone(&ctx, view, &dialogs);
        if changed {
            // Show the new state in every window right away, not with their next poll.
            ctx.request_repaint_of(egui::ViewportId::ROOT);
            for dialog in &dialogs {
                ctx.request_repaint_of(dialog.viewport_id());
            }
        }
        self.save_if_idle(&ctx);
        self.schedule_repaint(&ctx);
        dialogs
    }

    /// Redraws the current window soon while something moves (playing sounds, a loading waveform,
    /// a download, a recording), else now and then to pick up background events.
    fn schedule_repaint(&self, ctx: &egui::Context) {
        let loading = self
            .state
            .editor
            .as_ref()
            .is_some_and(|editor| editor.waveform == WaveformState::Loading)
            || self
                .state
                .url_import
                .as_ref()
                .is_some_and(UrlImport::is_running)
            || (self.state.record.as_ref()).is_some_and(RecordDialog::is_busy);
        ctx.request_repaint_after(if self.state.playing.is_empty() && !loading {
            IDLE_POLL
        } else {
            PLAYING_REPAINT
        });
    }
}
