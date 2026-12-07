//! [`Recorder`] on CoreAudio through `cpal`. A capture stream feeds a ring buffer from its
//! real-time callback; a writer on the recorder thread resamples to 48 kHz, writes 16-bit stereo
//! WAV and reports the level.
//!
//! "What's playing" records the default output device: `cpal` turns an input stream on an
//! output-only device into a CoreAudio process tap (macOS 14.6+), which captures the system mix
//! without touching the microphone.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, SupportedStreamConfig};
use rtrb::{Consumer, RingBuffer};

use super::{MAX_LENGTH, RecordEvent, RecordSource, Recorder, set_private, staging_file};
use crate::audio::resample::{StereoResampler, pop_stereo, push_stereo};
use crate::audio::{CHANNELS, SAMPLE_RATE};

/// How often recorded audio is written and the level reported.
const WRITE_INTERVAL: Duration = Duration::from_millis(50);
/// Frames written per interval: 50 ms at 48 kHz.
const WRITE_FRAMES: usize = (SAMPLE_RATE as usize) / 20;

/// What to do with the recording when it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finish {
    Keep,
    Discard,
}

pub struct CoreAudioRecorder {
    running: Option<Running>,
    sender: Sender<RecordEvent>,
    events: Receiver<RecordEvent>,
}

struct Running {
    finish: Sender<Finish>,
    thread: JoinHandle<()>,
}

impl CoreAudioRecorder {
    pub fn new() -> Self {
        let (sender, events) = mpsc::channel();
        Self {
            running: None,
            sender,
            events,
        }
    }

    fn finish(&mut self, finish: Finish) {
        if let Some(running) = self.running.take() {
            // Fails only if the thread already ended (an error or the length limit).
            let _ = running.finish.send(finish);
            // Quick: it only writes what's left and renames the file.
            let _ = running.thread.join();
        }
    }
}

impl Default for CoreAudioRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder for CoreAudioRecorder {
    fn start(&mut self, source: &RecordSource, path: &Path) {
        self.cancel();
        while self.events.try_recv().is_ok() {}
        let (finish, finish_rx) = mpsc::channel();
        let source = source.clone();
        let path = path.to_owned();
        let report = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("recorder".to_owned())
            .spawn(move || record(&source, &path, &finish_rx, &report));
        match spawned {
            Ok(thread) => self.running = Some(Running { finish, thread }),
            Err(error) => {
                let _ = self.sender.send(RecordEvent::Failed(format!(
                    "Could not start recording: {error}"
                )));
            }
        }
    }

    fn stop(&mut self) {
        self.finish(Finish::Keep);
    }

    fn cancel(&mut self) {
        self.finish(Finish::Discard);
    }

    fn poll(&mut self) -> Vec<RecordEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for CoreAudioRecorder {
    fn drop(&mut self) {
        self.cancel();
    }
}

type Report = Sender<RecordEvent>;

/// Records into the staging file until told to finish, then moves it into place or removes it.
fn record(source: &RecordSource, path: &Path, finish: &Receiver<Finish>, report: &Report) {
    let staging = staging_file(path);
    let event = match capture(source, &staging, finish, report) {
        Ok(Finish::Keep) => match fs::rename(&staging, path) {
            Ok(()) => RecordEvent::Done(path.to_owned()),
            Err(error) => {
                RecordEvent::Failed(format!("Could not save {}: {error}", path.display()))
            }
        },
        Ok(Finish::Discard) => {
            let _ = fs::remove_file(&staging);
            return;
        }
        Err(message) => RecordEvent::Failed(message),
    };
    if !matches!(event, RecordEvent::Done(_)) {
        let _ = fs::remove_file(&staging);
    }
    let _ = report.send(event);
}

/// Opens the capture stream and writes to `staging` until told to finish (or [`MAX_LENGTH`]).
fn capture(
    source: &RecordSource,
    staging: &Path,
    finish: &Receiver<Finish>,
    report: &Report,
) -> Result<Finish, String> {
    let host = cpal::default_host();
    let (device, loopback) = open_device(&host, source)?;
    let config = stream_config(&device, loopback)?;
    let channels = usize::from(config.channels());
    let rate = config.sample_rate();
    let capacity = 2 * rate as usize * CHANNELS;
    let (mut producer, mut consumer) = RingBuffer::new(capacity);
    let received = Arc::new(AtomicBool::new(false));
    let (error_tx, error_rx) = mpsc::channel();
    let callback_received = Arc::clone(&received);

    let stream = device
        .build_input_stream::<f32, _, _>(
            config.config(),
            move |data, _| {
                if !data.is_empty() {
                    callback_received.store(true, Ordering::Relaxed);
                }
                push_stereo(data, channels, &mut producer);
            },
            move |error| {
                if !matches!(
                    error.kind(),
                    cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged
                ) {
                    let _ = error_tx.send(error.to_string());
                }
            },
            None,
        )
        .map_err(|error| format!("Could not open the recording stream: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start the recording stream: {error}"))?;

    let spec = hound::WavSpec {
        channels: CHANNELS as u16,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    if matches!(fs::symlink_metadata(staging), Ok(metadata) if metadata.file_type().is_symlink()) {
        return Err(format!(
            "Refusing to write through the symlink {}.",
            staging.display()
        ));
    }
    let mut writer = hound::WavWriter::create(staging, spec)
        .map_err(|error| format!("Could not create {}: {error}", staging.display()))?;
    set_private(staging);
    let mut resampler = StereoResampler::new(rate);
    let mut block = vec![0.0; WRITE_FRAMES * CHANNELS];
    let needed = needed_source_frames(rate);
    let mut samples: u64 = 0;
    let mut next = Instant::now() + WRITE_INTERVAL;
    let result = 'record: loop {
        match finish.try_recv() {
            Ok(finish) => {
                if finish == Finish::Keep
                    && let Err(error) = write_remaining(
                        &mut resampler,
                        &mut consumer,
                        &mut writer,
                        &mut samples,
                        rate,
                    )
                {
                    break Err(error);
                }
                break Ok(finish);
            }
            // The recorder is gone; don't leave the stream and file behind.
            Err(TryRecvError::Disconnected) => break Ok(Finish::Discard),
            Err(TryRecvError::Empty) => {}
        }
        if let Ok(error) = error_rx.try_recv() {
            break Err(format!("Recording stopped: {error}"));
        }
        if received.load(Ordering::Relaxed) {
            // Only whole intervals that actually arrived: writing a fixed block would insert
            // silence on every callback jitter and drift against the capture clock.
            while consumer.slots() / CHANNELS >= needed {
                match write_interval(&mut resampler, &mut consumer, &mut writer, &mut block) {
                    Ok(level) => {
                        samples += block.len() as u64;
                        let length = length_of(samples);
                        let _ = report.send(RecordEvent::Progress { level, length });
                        if length >= MAX_LENGTH {
                            break 'record Ok(Finish::Keep);
                        }
                    }
                    Err(error) => break 'record Err(error),
                }
            }
        }
        next += WRITE_INTERVAL;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            next = now;
        }
    };
    let _ = stream.pause();
    drop(stream);
    // The callback can still have delivered a block between the loop's last read and the pause.
    if matches!(result, Ok(Finish::Keep))
        && let Err(error) = write_remaining(
            &mut resampler,
            &mut consumer,
            &mut writer,
            &mut samples,
            rate,
        )
    {
        return Err(error);
    }

    match result {
        Ok(Finish::Keep) => {
            if !received.load(Ordering::Relaxed) {
                return Err(format!(
                    "Nothing was recorded: no audio arrived from “{}”.",
                    source.label()
                ));
            }
            writer
                .finalize()
                .map_err(|error| format!("Could not finish the recording: {error}"))?;
            Ok(Finish::Keep)
        }
        Ok(Finish::Discard) => Ok(Finish::Discard),
        Err(error) => Err(error),
    }
}

/// The device to record from, and whether it needs the loopback path.
fn open_device(host: &cpal::Host, source: &RecordSource) -> Result<(Device, bool), String> {
    match source {
        RecordSource::DefaultMicrophone => host
            .default_input_device()
            .map(|device| (device, false))
            .ok_or_else(|| "No default microphone found.".to_owned()),
        RecordSource::WhatsPlaying => host
            .default_output_device()
            .map(|device| (device, true))
            .ok_or_else(|| "No default output device found to record from.".to_owned()),
        RecordSource::Device { name, .. } => host
            .input_devices()
            .map_err(|error| format!("Could not list input devices: {error}"))?
            .find(|device| {
                device
                    .id()
                    .ok()
                    .is_some_and(|device_id| device_id.to_string() == *name)
            })
            .map(|device| (device, false))
            .ok_or_else(|| format!("The input device “{}” is not available.", source.label())),
    }
}

fn write_remaining(
    resampler: &mut StereoResampler,
    consumer: &mut Consumer<f32>,
    writer: &mut hound::WavWriter<std::io::BufWriter<fs::File>>,
    samples: &mut u64,
    rate: u32,
) -> Result<(), String> {
    let available = consumer.slots() / CHANNELS;
    if available == 0 {
        return Ok(());
    }
    let output_frames =
        (available as f64 * f64::from(SAMPLE_RATE) / f64::from(rate)).ceil() as usize + 2;
    let mut block = vec![0.0; output_frames * CHANNELS];
    resampler.fill(&mut block, || pop_stereo(consumer));
    write_block(writer, &block)?;
    *samples += block.len() as u64;
    Ok(())
}

/// A 32-bit float configuration at the device's current rate.
fn stream_config(device: &Device, loopback: bool) -> Result<SupportedStreamConfig, String> {
    let name = device.to_string();
    let (default, ranges): (SupportedStreamConfig, Vec<_>) = if loopback {
        let default = device
            .default_output_config()
            .map_err(|error| format!("Could not read the output format of “{name}”: {error}"))?;
        let ranges = device
            .supported_output_configs()
            .map_err(|error| format!("Could not read the output formats of “{name}”: {error}"))?
            .collect();
        (default, ranges)
    } else {
        let default = device
            .default_input_config()
            .map_err(|error| format!("Could not read the input format of “{name}”: {error}"))?;
        let ranges = device
            .supported_input_configs()
            .map_err(|error| format!("Could not read the input formats of “{name}”: {error}"))?
            .collect();
        (default, ranges)
    };
    if default.sample_format() == SampleFormat::F32 {
        return Ok(default);
    }
    let rate = default.sample_rate();
    for range in ranges {
        if range.sample_format() == SampleFormat::F32
            && let Some(config) = range.try_with_sample_rate(rate)
        {
            return Ok(config);
        }
    }
    Err(format!("“{name}” does not support 32-bit float audio."))
}

/// Source frames needed for one written interval: its share at the capture rate plus the
/// resampler's two lookahead frames.
fn needed_source_frames(rate: u32) -> usize {
    (WRITE_FRAMES as f64 * f64::from(rate) / f64::from(SAMPLE_RATE)).ceil() as usize + 2
}

/// Writes one interval of 48 kHz audio; returns the interval's peak.
fn write_interval(
    resampler: &mut StereoResampler,
    consumer: &mut Consumer<f32>,
    writer: &mut hound::WavWriter<std::io::BufWriter<fs::File>>,
    block: &mut [f32],
) -> Result<f32, String> {
    resampler.fill(block, || pop_stereo(consumer));
    write_block(writer, block)
}

fn write_block(
    writer: &mut hound::WavWriter<std::io::BufWriter<fs::File>>,
    block: &[f32],
) -> Result<f32, String> {
    let mut peak = 0.0_f32;
    for &sample in block {
        peak = peak.max(sample.abs());
        writer
            .write_sample(to_i16(sample))
            .map_err(|error| format!("Could not write the recording: {error}"))?;
    }
    Ok(peak)
}

fn length_of(samples: u64) -> Duration {
    let frames = samples / (CHANNELS as u64);
    Duration::from_secs_f64(frames as f64 / f64::from(SAMPLE_RATE))
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_interval_waits_for_its_source_frames() {
        assert_eq!(needed_source_frames(SAMPLE_RATE), WRITE_FRAMES + 2);
        assert_eq!(needed_source_frames(96_000), WRITE_FRAMES * 2 + 2);
        assert_eq!(
            needed_source_frames(44_100),
            (WRITE_FRAMES as f64 * 44_100.0 / 48_000.0).ceil() as usize + 2
        );
    }
}
