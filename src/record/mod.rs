//! Recording sounds: a [`Recorder`] captures a microphone, any other input device or what's playing
//! on the default output into a WAV file in a tab's folder.

#[cfg(target_os = "macos")]
pub mod coreaudio;
#[cfg(target_os = "linux")]
pub mod pipewire;

#[cfg(target_os = "macos")]
pub use coreaudio::CoreAudioRecorder as SystemRecorder;
#[cfg(target_os = "linux")]
pub use pipewire::PipeWireRecorder as SystemRecorder;

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Recordings stop by themselves after this long.
pub const MAX_LENGTH: Duration = Duration::from_secs(10 * 60);

/// What to record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RecordSource {
    /// The default input device (follows the session's default).
    #[default]
    DefaultMicrophone,
    /// What's playing on the default output device: its monitor on Linux, a CoreAudio process tap
    /// on macOS.
    WhatsPlaying,
    /// An input device by its platform id (PipeWire `node.name`, or the CoreAudio device id).
    Device { name: String, description: String },
}

impl RecordSource {
    /// What to show the user.
    pub fn label(&self) -> &str {
        match self {
            Self::DefaultMicrophone => "Default microphone",
            Self::WhatsPlaying => "What's playing (desktop audio)",
            Self::Device { description, .. } => description,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RecordEvent {
    /// The loudest sample (0–1) since the last progress, and how much is recorded so far.
    Progress { level: f32, length: Duration },
    /// The recording is in its file now.
    Done(PathBuf),
    /// Why the recording failed, for the user; nothing was kept.
    Failed(String),
}

/// Records one sound at a time. The app polls it once per frame.
pub trait Recorder: Send {
    /// Starts recording `source` into the new WAV file `path`, cancelling a running recording.
    /// Until it's done, the audio goes into a hidden file next to it, so it never shows up as a
    /// sound half-written.
    fn start(&mut self, source: &RecordSource, path: &Path);
    /// Finishes the running recording; [`RecordEvent::Done`] follows once the file is in place.
    fn stop(&mut self);
    /// Stops the running recording, if any, and removes what it recorded.
    fn cancel(&mut self);
    /// The events since the last call.
    fn poll(&mut self) -> Vec<RecordEvent>;
}

/// The longest stem we generate; file systems cap names at 255 bytes.
const MAX_NAME_CHARS: usize = 100;

/// The file `name` would be saved as in `folder`: `<name>.wav`, made safe as a file name, numbered
/// (`<name> (2).wav`, …) if that's taken.
pub fn new_file(folder: &Path, name: &str) -> PathBuf {
    let stem = file_stem(name);
    // Bounded: `exists` is false for every suffix when the folder is missing or unreadable.
    (1..=9_999)
        .map(|n| match n {
            1 => folder.join(format!("{stem}.wav")),
            n => folder.join(format!("{stem} ({n}).wav")),
        })
        .find(|path| !path.exists())
        .unwrap_or_else(|| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            folder.join(format!("{stem} {nanos}.wav"))
        })
}

/// `name` without path separators and control characters, not hidden, not empty, and short enough.
fn file_stem(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim_start_matches('.').trim();
    if cleaned.is_empty() {
        "Recording".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Where a recording into `path` goes until it's done: a hidden file in the same folder, so the
/// rename at the end is atomic and the folder watcher ignores it meanwhile.
pub fn staging_file(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    path.with_file_name(format!(".soundboars-recording-{name}"))
}

/// A recording can contain voice; it is readable by its owner only.
#[cfg(unix)]
pub(crate) fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!("could not set permissions of {}: {error}", path.display());
    }
}

#[cfg(not(unix))]
pub(crate) fn set_private(_path: &Path) {}

/// `m:ss`, for the dialog.
pub fn format_length(length: Duration) -> String {
    let secs = length.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_files_are_safe_and_never_overwrite() {
        let dir = tempfile::tempdir().expect("temp dir");
        let folder = dir.path();
        assert_eq!(
            new_file(folder, " Boss music "),
            folder.join("Boss music.wav")
        );
        assert_eq!(new_file(folder, "a/b"), folder.join("a_b.wav"));
        assert_eq!(new_file(folder, "..hidden"), folder.join("hidden.wav"));
        assert_eq!(new_file(folder, "  "), folder.join("Recording.wav"));

        std::fs::write(folder.join("Take.wav"), b"").expect("write");
        std::fs::write(folder.join("Take (2).wav"), b"").expect("write");
        assert_eq!(new_file(folder, "Take"), folder.join("Take (3).wav"));
    }

    #[test]
    fn a_missing_folder_or_a_huge_name_still_returns() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing");
        assert_eq!(new_file(&missing, "Take"), missing.join("Take.wav"));

        let long = "a".repeat(500);
        let path = new_file(dir.path(), &long);
        let name = path.file_name().expect("a file name").to_string_lossy();
        assert!(name.chars().count() <= MAX_NAME_CHARS + 4, "{name}");
        assert!(name.ends_with(".wav"), "{name}");
    }

    #[test]
    fn staging_files_are_hidden_next_to_the_file() {
        assert_eq!(
            staging_file(Path::new("/sounds/Take.wav")),
            Path::new("/sounds/.soundboars-recording-Take.wav")
        );
    }

    #[test]
    fn lengths_show_minutes_and_seconds() {
        assert_eq!(format_length(Duration::from_millis(5_900)), "0:05");
        assert_eq!(format_length(Duration::from_secs(61)), "1:01");
    }
}
