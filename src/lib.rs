//! SoundBoars: a soundboard that plays sounds locally and injects them into voice chat
//! applications (PipeWire on Linux, CoreAudio on macOS).

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("SoundBoars supports Linux (PipeWire) and macOS (CoreAudio) only.");

pub mod app;
pub mod audio;
pub mod color;
pub mod config;
pub mod hotkeys;
pub mod import;
pub mod library;
pub mod midi;
pub mod plays;
pub mod record;
