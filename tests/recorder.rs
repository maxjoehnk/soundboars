#![cfg(target_os = "linux")]
//! End-to-end tests of `PipeWireRecorder` against a real PipeWire daemon: it records an input
//! device (a fake microphone) and what's playing on the default sink into WAV files, and leaves
//! nothing behind when cancelled. Runs only with `SOUNDBOARS_REQUIRE_PIPEWIRE=1` (see
//! `common::pipewire_required`).

mod common;

use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use common::{FakeMic, TIMEOUT, assert_tone, sine_wav, wait_for_node};
use soundboars::record::pipewire::PipeWireRecorder;
use soundboars::record::{RecordEvent, RecordSource, Recorder, staging_file};

const MIC: &str = "soundboars-test-recorder-mic";
/// How much to record; the first moments may be silent while the stream gets linked.
const LENGTH: Duration = Duration::from_millis(1500);

#[test]
fn records_an_input_device() {
    if !common::pipewire_required() {
        return;
    }
    let _mic = FakeMic::start(MIC, "Recorder Test Mic", &sine_wav("recorder-mic", 1000.0));
    wait_for_node(MIC);
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("Mic.wav");
    let source = RecordSource::Device {
        name: MIC.to_owned(),
        description: "Recorder Test Mic".to_owned(),
    };

    let (left, right) = record(&source, &path);

    // The microphone is mono: it must be on both channels.
    assert_tone("the recorded microphone (left)", &left, 1000.0, 0.5);
    assert_tone("the recorded microphone (right)", &right, 1000.0, 0.5);
}

#[test]
fn records_whats_playing() {
    if !common::pipewire_required() {
        return;
    }
    let _player = Player::start(&sine_wav("recorder-playing", 600.0));
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("Desktop.wav");

    let (left, right) = record(&RecordSource::WhatsPlaying, &path);

    assert_tone("the recorded sink monitor (left)", &left, 600.0, 0.5);
    assert_tone("the recorded sink monitor (right)", &right, 600.0, 0.5);
}

#[test]
fn a_cancelled_recording_leaves_nothing_behind() {
    if !common::pipewire_required() {
        return;
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("Gone.wav");
    let mut recorder = PipeWireRecorder::new();
    recorder.start(&RecordSource::WhatsPlaying, &path);
    wait_for_length(&mut recorder, Duration::from_millis(200));

    recorder.cancel();

    let names: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read the folder")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(names.is_empty(), "{names:?}");
    let failed = recorder
        .poll()
        .into_iter()
        .find(|event| matches!(event, RecordEvent::Done(_) | RecordEvent::Failed(_)));
    assert_eq!(failed, None);
}

/// Records `source` into `path` for [`LENGTH`] and returns the file's left and right channel.
fn record(source: &RecordSource, path: &Path) -> (Vec<f32>, Vec<f32>) {
    let mut recorder = PipeWireRecorder::new();
    recorder.start(source, path);
    wait_for_length(&mut recorder, LENGTH);
    recorder.stop();

    let events = recorder.poll();
    assert!(
        events.contains(&RecordEvent::Done(path.to_owned())),
        "{events:?}"
    );
    assert!(!staging_file(path).exists());
    let mut reader = hound::WavReader::open(path).expect("a WAV file");
    let spec = reader.spec();
    assert_eq!((spec.channels, spec.sample_rate), (2, 48_000));
    let samples: Vec<i16> = reader
        .samples::<i16>()
        .collect::<Result<_, _>>()
        .expect("16-bit samples");
    let channel = |index: usize| {
        let frames = samples.as_chunks::<2>().0.iter();
        frames
            .map(|frame| f32::from(frame[index]) / f32::from(i16::MAX))
            .collect()
    };
    (channel(0), channel(1))
}

/// Polls until the recording is at least `length` long; fails on an error.
fn wait_for_length(recorder: &mut PipeWireRecorder, length: Duration) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        for event in recorder.poll() {
            match event {
                RecordEvent::Progress { length: so_far, .. } if so_far >= length => return,
                RecordEvent::Failed(error) => panic!("recording failed: {error}"),
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "the recording never got long enough"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `pw-cat` playing a WAV file on the default sink.
struct Player(Child);

impl Player {
    fn start(wav: &Path) -> Self {
        let child = Command::new("pw-cat")
            .args(["--playback", "--channels", "1"])
            .arg(wav)
            .spawn()
            .expect("pw-cat is installed");
        Self(child)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
