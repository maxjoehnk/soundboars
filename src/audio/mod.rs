//! Audio: decoding and caching sounds, mixing them on real-time threads, and the platform backend
//! that gets the mix into the graph (PipeWire on Linux, CoreAudio on macOS). [`AudioEngine`] is the
//! API the rest of the app uses.

mod controller;
pub mod decode;
mod engine;
mod event;
mod format;
#[cfg(target_os = "linux")]
pub mod graph;
pub mod level;
#[cfg(target_os = "linux")]
pub mod link_plan;
pub mod loader;
pub mod mixer;
#[cfg(target_os = "linux")]
mod output;
#[cfg(target_os = "macos")]
pub(crate) mod resample;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "macos")]
mod service_macos;
pub mod sine;
mod target;
#[cfg(target_os = "linux")]
mod virtual_mic;
pub mod waveform;

pub use controller::{Destination, EngineEvent, PlayRequest, Playing, Trim};
pub use engine::{AudioEngine, PlayHandle};
pub use event::Event;
pub use format::{CHANNELS, SAMPLE_RATE};
pub use mixer::{Retrigger, VoiceId};
#[cfg(target_os = "linux")]
pub(crate) use output::format_pod;
#[cfg(target_os = "linux")]
pub use output::{INJECT_NODE_NAME, LOCAL_NODE_NAME, RECORDER_NODE_NAME};
#[cfg(target_os = "linux")]
pub use service::PipeWireService;
#[cfg(target_os = "macos")]
pub use service_macos::MacAudioService;
pub use target::{Port, RecordingApp, Source, sums_channels};
#[cfg(target_os = "linux")]
pub use virtual_mic::{VIRTUAL_MIC_DESCRIPTION, VIRTUAL_MIC_NODE_NAME};
pub use waveform::{Peak, Waveform};

/// Fills interleaved stereo f32 frames at [`SAMPLE_RATE`]. Runs on an audio thread (PipeWire's
/// data thread on Linux, macOS's render thread): it must not allocate, lock, log or block.
pub type Render = Box<dyn FnMut(&mut [f32]) + Send>;

/// What the backend's output streams play.
pub struct Renders {
    /// The call mix (sounds, and on macOS a virtual output device's microphone).
    pub inject: Render,
    /// The local mix, going to the default output.
    pub local: Render,
}

/// The platform's audio service: the PipeWire thread on Linux, the CoreAudio thread on macOS.
#[cfg(target_os = "linux")]
pub type AudioService = service::PipeWireService;
#[cfg(target_os = "macos")]
pub type AudioService = service_macos::MacAudioService;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[cfg(target_os = "linux")]
    #[error("PipeWire: {0}")]
    PipeWire(#[from] pipewire::Error),
    #[cfg(target_os = "linux")]
    #[error("could not build the stream's audio format")]
    Format,
    #[error("audio backend: {0}")]
    Backend(String),
    #[error("could not start a thread: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("the audio thread stopped unexpectedly")]
    ThreadGone,
}
