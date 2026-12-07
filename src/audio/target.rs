//! What sounds can be injected into, independent of the platform's audio graph: on Linux an app's
//! recording stream (PipeWire), on macOS an output device (CoreAudio). The input devices one can
//! record from are described by the same [`Source`] type.

/// A port of a node, identified by its global id and its `audio.channel` (`FL`, `FR`, `MONO`, …).
/// macOS output devices are treated as stereo and have no ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub id: u32,
    pub channel: String,
}

/// Something sounds can be injected into: on Linux an application stream that records audio
/// (e.g. a voice chat app listening to the microphone), on macOS an output device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingApp {
    /// Stable within a run; on macOS derived from the device's persistent id.
    pub node_id: u32,
    pub app_name: String,
    /// On Linux the process binary, on macOS the output device's persistent id.
    pub process_binary: Option<String>,
    pub media_name: Option<String>,
    pub ports: Vec<Port>,
}

/// A device that captures audio, e.g. a microphone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub node_id: u32,
    /// Linux: `node.name`, what the `default` metadata names. macOS: the device's persistent id,
    /// which is what the recorder opens.
    pub name: String,
    /// What to show the user: `node.description`, else `node.nick`, else `node.name`; on macOS
    /// the device's name.
    pub description: String,
    /// `priority.session`; the session manager prefers higher ones as default. Unused on macOS.
    pub priority: i64,
}

/// Whether a target with these input ports gets several of our channels summed into one port (see
/// Linux's `link_plan::plan_links`), which doubles the level of a centred sound. macOS devices
/// have no ports and receive both channels separately.
pub fn sums_channels(inputs: &[Port]) -> bool {
    inputs.len() == 1 || inputs.iter().any(|port| port.channel == "MONO")
}
