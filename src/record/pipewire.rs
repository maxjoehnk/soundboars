//! [`Recorder`] with a PipeWire capture stream (`soundboars-recorder`) on a `recorder` thread of its
//! own per recording. The stream's real-time callback only copies the samples into a ring buffer;
//! a timer on the thread's loop writes them to the WAV file (16-bit, 48 kHz stereo) and reports the
//! level. "Default microphone" lets the session manager connect the stream to the default source,
//! "What's playing" to the default sink's monitor (`stream.capture.sink`), a device by
//! `target.object`.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pipewire as pw;
use pw::context::ContextRc;
use pw::main_loop::MainLoopRc;
use pw::properties::properties;
use pw::spa;
use pw::stream::{Stream, StreamFlags, StreamRc, StreamState};
use rtrb::{Consumer, Producer, RingBuffer};
use spa::pod::Pod;

use super::{MAX_LENGTH, RecordEvent, RecordSource, Recorder, set_private, staging_file};
use crate::audio::{CHANNELS, RECORDER_NODE_NAME, SAMPLE_RATE, format_pod};

/// How often the recorded audio is written to the file and the level reported.
const WRITE_INTERVAL: Duration = Duration::from_millis(50);
/// Room for two seconds of audio between the real-time callback and the writer.
const RING_SAMPLES: usize = 2 * SAMPLE_RATE as usize * CHANNELS;

/// What to do with the recording when it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finish {
    Keep,
    Discard,
}

pub struct PipeWireRecorder {
    running: Option<Running>,
    sender: mpsc::Sender<RecordEvent>,
    events: mpsc::Receiver<RecordEvent>,
}

struct Running {
    finish: pw::channel::Sender<Finish>,
    thread: JoinHandle<()>,
}

impl PipeWireRecorder {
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

impl Default for PipeWireRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder for PipeWireRecorder {
    fn start(&mut self, source: &RecordSource, path: &Path) {
        self.cancel();
        while self.events.try_recv().is_ok() {}
        let (finish, finish_rx) = pw::channel::channel();
        let source = source.clone();
        let path = path.to_owned();
        let report = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("recorder".to_owned())
            .spawn(move || record(&source, &path, finish_rx, &report));
        match spawned {
            Ok(thread) => self.running = Some(Running { finish, thread }),
            Err(error) => {
                let message = format!("Could not start recording: {error}");
                let _ = self.sender.send(RecordEvent::Failed(message));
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

impl Drop for PipeWireRecorder {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Where the recording thread's events go. Sending fails only if the recorder is gone, and then
/// nobody is interested.
type Report = mpsc::Sender<RecordEvent>;

/// Records into the staging file until told to finish, then moves it into place or removes it.
fn record(
    source: &RecordSource,
    path: &Path,
    finish: pw::channel::Receiver<Finish>,
    report: &Report,
) {
    pw::init();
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

/// Runs the capture stream until told to finish (or [`MAX_LENGTH`] is reached) and returns what
/// to do with the file, which is complete when it returns [`Finish::Keep`].
fn capture(
    source: &RecordSource,
    staging: &Path,
    finish: pw::channel::Receiver<Finish>,
    report: &Report,
) -> Result<Finish, String> {
    let pipewire = |error: pw::Error| format!("PipeWire: {error}");
    let main_loop = MainLoopRc::new(None).map_err(pipewire)?;
    let context = ContextRc::new(&main_loop, None).map_err(pipewire)?;
    let core = context.connect_rc(None).map_err(pipewire)?;
    let (producer, consumer) = RingBuffer::new(RING_SAMPLES);
    if matches!(fs::symlink_metadata(staging), Ok(metadata) if metadata.file_type().is_symlink()) {
        return Err(format!(
            "Refusing to write through the symlink {}.",
            staging.display()
        ));
    }
    let writer = hound::WavWriter::create(staging, wav_spec())
        .map_err(|error| format!("Could not create {}: {error}", staging.display()))?;
    set_private(staging);
    let state = Rc::new(RefCell::new(Capture {
        writer: Some(writer),
        consumer,
        samples: 0,
        finish: None,
        error: None,
    }));

    let stream = StreamRc::new(core.clone(), RECORDER_NODE_NAME, stream_properties(source))
        .map_err(pipewire)?;
    let _listener = stream
        .add_local_listener_with_user_data(producer)
        .process(process)
        .state_changed({
            let state = Rc::clone(&state);
            let main_loop = main_loop.clone();
            move |_, _, _, new| {
                if let StreamState::Error(message) = new {
                    state.borrow_mut().error = Some(format!("PipeWire: {message}"));
                    main_loop.quit();
                }
            }
        })
        .register()
        .map_err(pipewire)?;
    let format = format_pod().map_err(|error| error.to_string())?;
    let format = Pod::from_bytes(&format).ok_or("invalid stream format")?;
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    stream
        .connect(spa::utils::Direction::Input, None, flags, &mut [format])
        .map_err(pipewire)?;

    let _finish = finish.attach(main_loop.loop_(), {
        let state = Rc::clone(&state);
        let main_loop = main_loop.clone();
        move |finish| {
            state.borrow_mut().finish = Some(finish);
            main_loop.quit();
        }
    });
    let timer = main_loop.loop_().add_timer({
        let state = Rc::clone(&state);
        let main_loop = main_loop.clone();
        let report = report.clone();
        move |_| {
            let mut capture = state.borrow_mut();
            match capture.write() {
                Ok(level) => {
                    let length = capture.length();
                    let _ = report.send(RecordEvent::Progress { level, length });
                    if length >= MAX_LENGTH {
                        capture.finish = Some(Finish::Keep);
                        main_loop.quit();
                    }
                }
                Err(error) => {
                    capture.error = Some(error);
                    main_loop.quit();
                }
            }
        }
    });
    // Fails only for an invalid timer, which `add_timer` just created.
    let _ = timer
        .update_timer(Some(WRITE_INTERVAL), Some(WRITE_INTERVAL))
        .into_result();
    main_loop.run();
    let _ = stream.disconnect();

    let mut capture = state.borrow_mut();
    if let Some(error) = capture.error.take() {
        return Err(error);
    }
    let finish = capture.finish.unwrap_or(Finish::Discard);
    if finish == Finish::Keep {
        capture.write()?;
        if capture.samples == 0 {
            return Err(format!(
                "Nothing was recorded: no audio arrived from “{}”.",
                source.label()
            ));
        }
        capture.finalize()?;
    }
    Ok(finish)
}

/// The recording's file and the samples on their way to it.
struct Capture {
    /// `None` once finalized.
    writer: Option<hound::WavWriter<std::io::BufWriter<fs::File>>>,
    consumer: Consumer<f32>,
    /// Written so far (interleaved, so frames × channels).
    samples: u64,
    finish: Option<Finish>,
    error: Option<String>,
}

impl Capture {
    /// Writes what arrived since the last call; returns its loudest sample.
    fn write(&mut self) -> Result<f32, String> {
        let Some(writer) = &mut self.writer else {
            return Ok(0.0);
        };
        let available = self.consumer.slots();
        // Can't fail: no more than what's there is read.
        let Ok(chunk) = self.consumer.read_chunk(available) else {
            return Ok(0.0);
        };
        let (first, second) = chunk.as_slices();
        let mut peak = 0.0_f32;
        for &sample in first.iter().chain(second) {
            peak = peak.max(sample.abs());
            writer
                .write_sample(to_i16(sample))
                .map_err(|error| format!("Could not write the recording: {error}"))?;
        }
        chunk.commit_all();
        self.samples += available as u64;
        Ok(peak.min(1.0))
    }

    fn length(&self) -> Duration {
        let frames = self.samples / CHANNELS as u64;
        Duration::from_secs_f64(frames as f64 / f64::from(SAMPLE_RATE))
    }

    fn finalize(&mut self) -> Result<(), String> {
        match self.writer.take() {
            Some(writer) => writer
                .finalize()
                .map_err(|error| format!("Could not write the recording: {error}")),
            None => Ok(()),
        }
    }
}

fn wav_spec() -> hound::WavSpec {
    hound::WavSpec {
        channels: CHANNELS as u16,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

fn stream_properties(source: &RecordSource) -> pw::properties::PropertiesBox {
    let mut properties = properties! {
        *pw::keys::NODE_NAME => RECORDER_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => "SoundBoars (recording)",
        *pw::keys::APP_NAME => "SoundBoars",
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Production",
    };
    match source {
        RecordSource::DefaultMicrophone => {}
        RecordSource::WhatsPlaying => properties.insert("stream.capture.sink", "true"),
        RecordSource::Device { name, .. } => properties.insert("target.object", name.as_str()),
    }
    properties
}

/// Real-time callback: copies the buffer's whole frames into the ring (dropping what doesn't fit).
/// Allocation-free.
fn process(stream: &Stream, producer: &mut Producer<f32>) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let chunk = data.chunk();
    let offset = chunk.offset() as usize;
    let size = chunk.size() as usize;
    let Some(bytes) = data.data() else {
        return;
    };
    let end = (offset + size).min(bytes.len());
    let bytes = &bytes[offset.min(end)..end];
    let usable = bytes.len() - bytes.len() % (CHANNELS * size_of::<f32>());
    let Ok(samples) = bytemuck::try_cast_slice::<u8, f32>(&bytes[..usable]) else {
        return; // Misaligned buffer; PipeWire maps buffers aligned, so this shouldn't happen.
    };
    let fits = samples.len().min(producer.slots());
    let whole_frames = fits - fits % CHANNELS;
    if let Ok(chunk) = producer.write_chunk_uninit(whole_frames) {
        chunk.fill_from_iter(samples.iter().copied());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_clamped_into_16_bit() {
        assert_eq!(to_i16(0.0), 0);
        assert_eq!(to_i16(1.0), i16::MAX);
        assert_eq!(to_i16(2.0), i16::MAX);
        assert_eq!(to_i16(-1.5), -i16::MAX);
    }

    #[test]
    fn the_source_decides_where_the_stream_connects() {
        let get = |source: &RecordSource, key: &str| {
            stream_properties(source).get(key).map(str::to_owned)
        };
        let mic = RecordSource::DefaultMicrophone;
        assert_eq!(get(&mic, "stream.capture.sink"), None);
        assert_eq!(get(&mic, "target.object"), None);
        assert_eq!(
            get(&RecordSource::WhatsPlaying, "stream.capture.sink").as_deref(),
            Some("true")
        );
        let device = RecordSource::Device {
            name: "alsa_input.usb".to_owned(),
            description: "USB Mic".to_owned(),
        };
        assert_eq!(
            get(&device, "target.object").as_deref(),
            Some("alsa_input.usb")
        );
        assert_eq!(get(&mic, "node.name").as_deref(), Some(RECORDER_NODE_NAME));
    }
}
