//! What the audio backend reports to the control thread, independent of PipeWire or CoreAudio.

use super::target::{RecordingApp, Source};

/// What the audio thread reports back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The targets sounds can be injected into; sent whenever the list changes. On Linux these
    /// are the apps that currently record audio, on macOS the output devices.
    RecordingApps(Vec<RecordingApp>),
    /// The microphone the virtual microphone mixes in, `None` if there is none. Linux: the default
    /// source. macOS: the default input, mixed in while the virtual-microphone entry is the target.
    Microphone(Option<String>),
    /// The input devices one can record from; sent whenever they change.
    Sources(Vec<Source>),
    /// The call target is also the default output: the shared stream plays the call mix, so the
    /// controller must use the inject mixer only (and previews too).
    SharedTarget(bool),
    /// An asynchronous backend error, e.g. a link or stream that couldn't be created.
    Error(String),
}
