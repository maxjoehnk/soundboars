//! The `soundboars` binary: wires the config, the audio engine, the folder watcher, the hotkey
//! backends and the UI.

use anyhow::Context as _;
use eframe::egui;
use soundboars::app::{
    APP_ID, App, AppWindows, AudioBackend, ICON_PNG, Services, SystemFolderPicker, SystemHotkeys,
};
use soundboars::audio::AudioEngine;
use soundboars::config::ConfigStore;
use soundboars::import::ytdlp::YtDlp;
use soundboars::library::trash::SystemTrash;
use soundboars::library::watch::NotifyWatcher;
use soundboars::midi::MidirInput;
use soundboars::record::SystemRecorder;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    add_homebrew_to_path();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = ConfigStore::default_location()?;
    tracing::info!("config: {}", config.path().display());
    let services = Services {
        audio: start_audio(),
        watcher: Box::new(NotifyWatcher::new().context("could not watch folders")?),
        folder_picker: Box::new(SystemFolderPicker),
        hotkeys: Box::new(SystemHotkeys),
        config,
        midi: Box::new(MidirInput::default()),
        downloader: Box::new(YtDlp::new()),
        recorder: Box::new(SystemRecorder::new()),
        trash: Box::new(SystemTrash),
    };
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).context("invalid window icon")?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_title("SoundBoars")
            .with_icon(icon)
            .with_inner_size([960.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SoundBoars",
        options,
        Box::new(|cc| Ok(Box::new(AppWindows::new(App::new(services, &cc.egui_ctx))))),
    )
    .map_err(|error| anyhow::anyhow!("could not open the window: {error}"))
}

/// The audio engine, or why there is none; the app still starts without it.
fn start_audio() -> Result<Box<dyn AudioBackend>, String> {
    match AudioEngine::start() {
        Ok(engine) => Ok(Box::new(engine)),
        Err(error) => {
            tracing::error!("could not start the audio engine: {error}");
            Err(error.to_string())
        }
    }
}

/// A bundle opened from Finder gets a minimal `PATH`, which misses Homebrew's `yt-dlp` and
/// `ffmpeg`. Put them in front before anything spawns a tool.
#[cfg(target_os = "macos")]
fn add_homebrew_to_path() {
    use std::env;
    use std::path::PathBuf;

    let mut path: Vec<PathBuf> = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]
    .into_iter()
    .filter(|dir| dir.is_dir())
    .collect();
    if let Some(existing) = env::var_os("PATH") {
        path.extend(env::split_paths(&existing));
    }
    if let Ok(joined) = env::join_paths(path) {
        // SAFETY: this runs before the app spawns any thread or process.
        unsafe { env::set_var("PATH", joined) };
    }
}
