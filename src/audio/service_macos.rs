//! The CoreAudio thread: owns the output streams through `cpal`, decides where they go, and feeds
//! them from a rendering thread. `cpal::Stream` isn't `Send`, so every stream lives on this thread;
//! the render thread owns the two mixers and writes 48 kHz stereo into lock-free rings that the
//! stream callbacks consume (and resample to the device's rate).
//!
//! Targets are output devices. A virtual output device (BlackHole, Loopback, …) is what a call app
//! can select as its microphone; while one is the target, the default input device is captured and
//! mixed in, so the call hears the user and the sounds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, DeviceDescription, DeviceType, SampleFormat, SupportedStreamConfig};
use rtrb::{Consumer, Producer, RingBuffer};

use super::resample::{StereoResampler, pop_stereo, push_stereo};
use super::target::{RecordingApp, Source};
use super::{AudioError, CHANNELS, Event, Render, Renders, SAMPLE_RATE};

/// How long the service thread waits for a command before looking at devices again.
const COMMAND_POLL: Duration = Duration::from_millis(100);
/// How often devices and defaults are re-read.
const DEVICE_POLL: Duration = Duration::from_secs(2);
/// Frames in one rendered block: 10 ms at 48 kHz.
const BLOCK_FRAMES: usize = (SAMPLE_RATE as usize) / 100;
const BLOCK_SAMPLES: usize = BLOCK_FRAMES * CHANNELS;
/// How much silence a new stream starts with.
const PREFILL_FRAMES: usize = (SAMPLE_RATE as usize) / 50; // 20 ms
/// The render thread keeps this much audio buffered: playback latency, and room for jitter.
const TARGET_FRAMES: usize = (SAMPLE_RATE as usize) / 12; // 83 ms
const TARGET_SAMPLES: usize = TARGET_FRAMES * CHANNELS;
/// Ring capacity: one second per stream.
const RING_FRAMES: usize = SAMPLE_RATE as usize;
const RING_SAMPLES: usize = RING_FRAMES * CHANNELS;
/// How often the render thread wakes up.
const RENDER_TICK: Duration = Duration::from_millis(5);

const NO_VIRTUAL_DEVICE: &str = "No virtual audio device found. Install BlackHole 2ch \
    (`brew install blackhole-2ch`), then choose it as the input device in your call; or pick an \
    output device to just play the sounds there.";

/// Where the inject stream goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    None,
    /// An output device, by its stable `node_id`.
    Device(u32),
    /// The first virtual output device, with the default microphone mixed in.
    VirtualMic,
}

#[derive(Debug, PartialEq, Eq)]
struct TargetChoice {
    id: Option<String>,
    mix_microphone: bool,
    error: Option<&'static str>,
}

/// Resolves a target against the current device list without touching streams.
fn choose_target(
    target: Target,
    outputs: &[DeviceInfo],
    virtual_device: Option<&DeviceInfo>,
) -> TargetChoice {
    match target {
        Target::None => TargetChoice {
            id: None,
            mix_microphone: false,
            error: None,
        },
        Target::Device(node_id) => match outputs.iter().find(|device| device.node_id == node_id) {
            Some(device) => TargetChoice {
                id: Some(device.id.clone()),
                mix_microphone: false,
                error: None,
            },
            None => TargetChoice {
                id: None,
                mix_microphone: false,
                error: Some("That output device is not available."),
            },
        },
        Target::VirtualMic => match virtual_device {
            Some(device) => TargetChoice {
                id: Some(device.id.clone()),
                mix_microphone: true,
                error: None,
            },
            None => TargetChoice {
                id: None,
                mix_microphone: false,
                error: Some(NO_VIRTUAL_DEVICE),
            },
        },
    }
}
enum Command {
    SetTarget(Target),
    Quit,
}

/// Handle to the CoreAudio thread.
pub struct MacAudioService {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl MacAudioService {
    /// Starts the CoreAudio thread, the streams and the render thread; reports events to `events`.
    pub fn start(
        renders: Renders,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, AudioError> {
        let (commands, receiver) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("coreaudio".to_owned())
            .spawn(move || run(renders, receiver, events, ready_tx))?;
        ready_rx.recv().map_err(|_| AudioError::ThreadGone)??;
        Ok(Self {
            commands,
            thread: Some(thread),
        })
    }

    /// Plays the call mix on the output device with this `node_id`, replacing any previous target.
    pub fn link_to(&self, node_id: u32) {
        self.send(Command::SetTarget(Target::Device(node_id)));
    }

    /// Selects the virtual output device and mixes the default microphone into it.
    pub fn use_virtual_mic(&self) {
        self.send(Command::SetTarget(Target::VirtualMic));
    }

    /// Stops playing the call mix anywhere; local playback continues.
    pub fn unlink(&self) {
        self.send(Command::SetTarget(Target::None));
    }

    fn send(&self, command: Command) {
        // Fails only if the thread is gone, and then there is nothing left to command.
        let _ = self.commands.send(command);
    }
}

impl Drop for MacAudioService {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    renders: Renders,
    commands: Receiver<Command>,
    events: impl Fn(Event) + Send + 'static,
    ready: SyncSender<Result<(), AudioError>>,
) {
    let (errors, error_rx) = mpsc::channel();
    let mut core = match Core::start(renders, Box::new(events), errors) {
        Ok(core) => core,
        Err(error) => {
            // `ready` fails only if `start` gave up waiting, and then nobody is interested.
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    core.poll();
    loop {
        match commands.recv_timeout(COMMAND_POLL) {
            Ok(Command::SetTarget(target)) => core.set_target(target),
            Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        for event in error_rx.try_iter() {
            core.emit(event);
        }
        core.poll();
    }
    core.shutdown();
}

/// Which mixer a physical output stream carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mix {
    Call,
    Local,
    /// The call and local device are the same: one stream plays the call mix; local is silent.
    Shared,
}

struct StreamSlot {
    device_id: String,
    mix: Mix,
    /// Kept alive for as long as the slot exists; dropping it stops the stream.
    _stream: cpal::Stream,
}

struct MicSlot {
    device_id: String,
    /// Kept alive for as long as the capture is wanted.
    _stream: cpal::Stream,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeviceInfo {
    /// The persistent `DeviceId`, e.g. `coreaudio:BlackHole2ch_UID`.
    id: String,
    /// What to show the user.
    name: String,
    /// Stable within a run; the API's target id.
    node_id: u32,
    virtual_device: bool,
}

impl DeviceInfo {
    fn of(device: &Device) -> Option<Self> {
        let id = device.id().ok()?.to_string();
        let description = device.description().ok();
        let name = description
            .as_ref()
            .map(|description| description.name().to_owned())
            .unwrap_or_else(|| device.to_string());
        let virtual_device = is_virtual(&id, &name, description.as_ref());
        let node_id = node_id(&id);
        Some(Self {
            id,
            name,
            node_id,
            virtual_device,
        })
    }

    fn target(&self) -> RecordingApp {
        RecordingApp {
            node_id: self.node_id,
            app_name: self.name.clone(),
            process_binary: Some(self.id.clone()),
            media_name: None,
            ports: Vec::new(),
        }
    }

    fn source(&self) -> Source {
        Source {
            node_id: self.node_id,
            name: self.id.clone(),
            description: self.name.clone(),
            priority: 0,
        }
    }
}

/// Whether this looks like a loopback device call apps can record from. `cpal`'s CoreAudio
/// description doesn't reliably mark virtual devices, so the type (when set), id, name and driver
/// are searched; anything else is a best-effort name heuristic.
fn is_virtual(id: &str, name: &str, description: Option<&DeviceDescription>) -> bool {
    if description.is_some_and(|description| description.device_type() == DeviceType::Virtual) {
        return true;
    }
    let driver = description
        .and_then(DeviceDescription::driver)
        .unwrap_or_default();
    let haystack = format!("{id} {name} {driver}").to_lowercase();
    [
        "blackhole",
        "soundflower",
        "sound siphon",
        "loopback",
        "virtual audio cable",
        "vb-cable",
        "existential audio",
        "audio hijack",
        "system audio",
        "teams audio",
    ]
    .iter()
    .any(|needle| haystack.contains(needle))
}

fn is_blackhole(device: &DeviceInfo) -> bool {
    format!("{} {}", device.name, device.id)
        .to_lowercase()
        .contains("blackhole")
}

/// The virtual output to use: BlackHole 2ch if present, else another BlackHole, else the first
/// virtual device.
fn preferred_virtual(outputs: &[DeviceInfo]) -> Option<&DeviceInfo> {
    let first = outputs.iter().find(|device| device.virtual_device)?;
    let blackholes = || {
        outputs
            .iter()
            .filter(|device| device.virtual_device && is_blackhole(device))
    };
    blackholes()
        .find(|device| is_blackhole_2ch(device))
        .or_else(|| blackholes().next())
        .or(Some(first))
}

fn is_blackhole_2ch(device: &DeviceInfo) -> bool {
    is_blackhole(device)
        && format!("{} {}", device.name, device.id)
            .to_lowercase()
            .contains("2ch")
}

/// 32-bit FNV-1a, so the same device keeps its id across runs.
fn node_id(id: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for byte in id.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

/// The outputs the app can inject into.
fn output_devices(host: &cpal::Host) -> Vec<DeviceInfo> {
    let mut devices: Vec<DeviceInfo> = host
        .output_devices()
        .into_iter()
        .flatten()
        .filter_map(|device| DeviceInfo::of(&device))
        .collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

/// The devices that can be recorded from.
fn input_devices(host: &cpal::Host) -> Vec<DeviceInfo> {
    let mut devices: Vec<DeviceInfo> = host
        .input_devices()
        .into_iter()
        .flatten()
        .filter_map(|device| DeviceInfo::of(&device))
        .collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

fn find_output(host: &cpal::Host, id: &str) -> Option<Device> {
    host.output_devices().ok()?.find(|device| {
        device
            .id()
            .ok()
            .is_some_and(|device_id| device_id.to_string() == id)
    })
}

fn find_input(host: &cpal::Host, id: &str) -> Option<Device> {
    host.input_devices().ok()?.find(|device| {
        device
            .id()
            .ok()
            .is_some_and(|device_id| device_id.to_string() == id)
    })
}

fn default_output(host: &cpal::Host) -> Option<(String, String)> {
    default_device(host.default_output_device())
}

fn default_input(host: &cpal::Host) -> Option<(String, String)> {
    default_device(host.default_input_device())
}

fn default_device(device: Option<Device>) -> Option<(String, String)> {
    let device = device?;
    let id = device.id().ok()?.to_string();
    let name = device
        .description()
        .ok()
        .map(|description| description.name().to_owned())
        .unwrap_or_else(|| device.to_string());
    Some((id, name))
}

/// The platform's thread state.
struct Core {
    host: cpal::Host,
    routes: Arc<Mutex<Routes>>,
    render_stop: Arc<AtomicBool>,
    render_thread: Option<JoinHandle<()>>,
    events: Box<dyn Fn(Event) + Send>,
    errors: Sender<Event>,
    outputs: Vec<DeviceInfo>,
    inputs: Vec<DeviceInfo>,
    default_output: Option<String>,
    default_input: Option<String>,
    target: Option<String>,
    /// Whether the virtual-microphone entry (not a plain device) selected the target.
    mix_mic: bool,
    /// The user asked for the virtual-microphone entry, even if no virtual device exists yet.
    virtual_mic_wanted: bool,
    /// The device the virtual-microphone entry chose, so a replug reconnects to it rather than
    /// silently switching to another loopback.
    virtual_mic_device: Option<String>,
    call: Option<StreamSlot>,
    local: Option<StreamSlot>,
    mic: Option<MicSlot>,
    mic_generation: u64,
    mic_error: Option<String>,
    /// Whether a failed stream open should be retried on the next device poll.
    output_retry: bool,
    /// The last output error, so a retry that fails the same way doesn't report it again.
    output_error: Option<String>,
    last_poll: Instant,
    reported_targets: Vec<RecordingApp>,
    reported_sources: Vec<Source>,
    reported_microphone: Option<String>,
    reported_shared: bool,
}

impl Core {
    fn start(
        renders: Renders,
        events: Box<dyn Fn(Event) + Send>,
        errors: Sender<Event>,
    ) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let routes = Arc::new(Mutex::new(Routes::default()));
        let render_stop = Arc::new(AtomicBool::new(false));
        let render_thread = {
            let routes = Arc::clone(&routes);
            let stop = Arc::clone(&render_stop);
            thread::Builder::new()
                .name("audio-render".to_owned())
                .spawn(move || render_loop(renders, routes, stop))?
        };
        let mut core = Self {
            host,
            routes,
            render_stop,
            render_thread: Some(render_thread),
            events,
            errors,
            outputs: Vec::new(),
            inputs: Vec::new(),
            default_output: None,
            default_input: None,
            target: None,
            mix_mic: false,
            virtual_mic_wanted: false,
            virtual_mic_device: None,
            call: None,
            local: None,
            mic: None,
            mic_generation: 0,
            mic_error: None,
            output_retry: false,
            output_error: None,
            last_poll: Instant::now() - DEVICE_POLL,
            reported_targets: Vec::new(),
            reported_sources: Vec::new(),
            reported_microphone: None,
            reported_shared: false,
        };
        core.poll();
        core.rebuild_outputs();
        Ok(core)
    }

    fn emit(&self, event: Event) {
        (self.events)(event);
    }

    fn shutdown(&mut self) {
        self.render_stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.render_thread.take() {
            let _ = thread.join();
        }
        self.call = None;
        self.local = None;
        self.mic = None;
        if let Ok(mut routes) = self.routes.lock() {
            *routes = Routes::default();
        }
    }

    fn set_target(&mut self, target: Target) {
        let virtual_mic = matches!(target, Target::VirtualMic);
        self.virtual_mic_wanted = virtual_mic;
        self.virtual_mic_device = None;
        let choice = choose_target(target, &self.outputs, self.virtual_output());
        if let Some(error) = choice.error {
            self.emit(Event::Error(error.to_owned()));
        }
        let mix_microphone = choice.mix_microphone;
        let id = choice.id;
        if virtual_mic {
            self.virtual_mic_device = id.clone();
        }
        if self.target == id && self.mix_mic == mix_microphone {
            return;
        }
        self.mix_mic = mix_microphone;
        self.target = id;
        self.rebuild_outputs();
    }

    fn virtual_output(&self) -> Option<&DeviceInfo> {
        preferred_virtual(&self.outputs)
    }

    /// Re-reads devices and defaults, and tells the app when something changed.
    fn poll(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_poll) < DEVICE_POLL {
            return;
        }
        self.last_poll = now;

        let outputs = output_devices(&self.host);
        let inputs = input_devices(&self.host);
        let default_output = default_output(&self.host);
        let default_input = default_input(&self.host);

        let target_list: Vec<RecordingApp> = outputs.iter().map(DeviceInfo::target).collect();
        if target_list != self.reported_targets {
            self.reported_targets = target_list.clone();
            self.emit(Event::RecordingApps(target_list));
        }
        let source_list: Vec<Source> = inputs.iter().map(DeviceInfo::source).collect();
        if source_list != self.reported_sources {
            self.reported_sources = source_list.clone();
            self.emit(Event::Sources(source_list));
        }
        let microphone = default_input.as_ref().map(|(_, name)| name.clone());
        if microphone != self.reported_microphone {
            self.reported_microphone = microphone.clone();
            self.emit(Event::Microphone(microphone));
        }

        let output_changed =
            default_output.as_ref().map(|(id, _)| id) != self.default_output.as_ref();
        self.outputs = outputs;
        self.inputs = inputs;
        self.default_output = default_output.map(|(id, _)| id);
        let input_id = default_input.map(|(id, _)| id);
        let input_changed = input_id != self.default_input;
        self.default_input = input_id;

        let mut target_lost = false;
        if let Some(target) = &self.target
            && !self.outputs.iter().any(|device| &device.id == target)
        {
            self.emit(Event::Error(
                "The output device is gone; sounds won't be injected until it is back.".to_owned(),
            ));
            self.target = None;
            self.mix_mic = false;
            target_lost = true;
        }
        // The default is the virtual microphone on a fresh install: keep looking for a virtual
        // output device instead of staying silent until the user re-picks it. A device that was
        // chosen explicitly is only reconnected, never replaced by a different loopback.
        let mut virtual_selected = false;
        if self.virtual_mic_wanted && self.target.is_none() {
            let id = match &self.virtual_mic_device {
                Some(id) if self.outputs.iter().any(|device| &device.id == id) => Some(id.clone()),
                Some(_) => None,
                None => self.virtual_output().map(|device| device.id.clone()),
            };
            if let Some(id) = id {
                self.virtual_mic_device = Some(id.clone());
                self.target = Some(id);
                self.mix_mic = true;
                virtual_selected = true;
            }
        }
        // A failed open is retried on the next poll; identical errors are reported only once.
        if output_changed || target_lost || virtual_selected || self.output_retry {
            self.rebuild_outputs();
        }
        if input_changed || self.mic.is_none() {
            self.update_mic();
        }
    }

    /// Opens the streams the current target and default output need, keeping unchanged ones.
    fn rebuild_outputs(&mut self) {
        let default = self.default_output.clone();
        let target = self.target.clone();
        let shared = target.is_some() && target == default;

        let desired_call = match (&target, shared) {
            (Some(id), true) => Some((id.clone(), Mix::Shared)),
            (Some(id), false) => Some((id.clone(), Mix::Call)),
            (None, _) => None,
        };
        let desired_local = if shared {
            None
        } else {
            default.clone().map(|id| (id, Mix::Local))
        };

        let current_call = self
            .call
            .as_ref()
            .map(|slot| (slot.device_id.clone(), slot.mix));
        let current_local = self
            .local
            .as_ref()
            .map(|slot| (slot.device_id.clone(), slot.mix));

        let call_matches = current_call == desired_call;
        let local_matches = current_local == desired_local;

        let mut new_call = None;
        let mut new_call_ring = None;
        let mut new_local = None;
        let mut new_local_ring = None;
        let mut retry = false;

        if !call_matches && let Some((id, mix)) = &desired_call {
            match find_output(&self.host, id).map(|device| self.open_output(&device, *mix)) {
                Some(Ok((slot, producer))) => {
                    new_call = Some(slot);
                    new_call_ring = Some(producer);
                }
                Some(Err(error)) => {
                    self.report_output_error(error);
                    retry = true;
                }
                None => {
                    self.report_output_error(format!("The output device {id} is not available."));
                    retry = true;
                }
            }
        }
        if !local_matches && let Some((id, mix)) = &desired_local {
            match find_output(&self.host, id).map(|device| self.open_output(&device, *mix)) {
                Some(Ok((slot, producer))) => {
                    new_local = Some(slot);
                    new_local_ring = Some(producer);
                }
                Some(Err(error)) => {
                    self.report_output_error(error);
                    retry = true;
                }
                None => {
                    self.report_output_error(format!("The output device {id} is not available."));
                    retry = true;
                }
            }
        }

        {
            let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
            if !call_matches {
                routes.call = new_call_ring;
                routes.call_epoch = routes.call_epoch.wrapping_add(1);
            }
            if !local_matches {
                routes.local = new_local_ring;
                routes.local_epoch = routes.local_epoch.wrapping_add(1);
            }
            routes.shared = shared;
        }

        if !call_matches {
            self.call = new_call;
        }
        if !local_matches {
            self.local = new_local;
        }
        if shared != self.reported_shared {
            self.reported_shared = shared;
            self.emit(Event::SharedTarget(shared));
        }
        self.update_mic();
        self.output_retry = retry;
        if !retry {
            self.output_error = None;
        }
    }

    fn open_output(
        &self,
        device: &Device,
        mix: Mix,
    ) -> Result<(StreamSlot, Producer<f32>), String> {
        let (mut producer, consumer) = RingBuffer::new(RING_SAMPLES);
        prefetch_silence(&mut producer);
        let config = output_config(device)?;
        let name = device
            .description()
            .ok()
            .map(|description| description.name().to_owned())
            .unwrap_or_else(|| device.to_string());
        let id = device.id().map_err(|error| error.to_string())?.to_string();
        let errors = self.errors.clone();
        let error_name = name.clone();
        let mut adapter = Adapter::new(consumer, config.sample_rate(), config.channels());
        let stream = device
            .build_output_stream::<f32, _, _>(
                config.config(),
                move |data, _| adapter.fill(data),
                move |error| report_stream_error(&errors, "audio output", &error_name, error),
                None,
            )
            .map_err(|error| format!("Could not open the output “{name}”: {error}"))?;
        stream
            .play()
            .map_err(|error| format!("Could not start the output “{name}”: {error}"))?;
        Ok((
            StreamSlot {
                device_id: id,
                mix,
                _stream: stream,
            },
            producer,
        ))
    }

    /// Opens the default microphone while the virtual microphone is the target.
    fn update_mic(&mut self) {
        let want = self.mix_mic && self.target.is_some();
        if !want {
            if self.mic.take().is_some() {
                self.set_mic(None);
            }
            return;
        }
        let Some(input_id) = self.default_input.clone() else {
            self.report_mic_error("No microphone found to mix into the virtual output.");
            return;
        };
        // Capturing the target itself would feed our own output back.
        if self.target.as_deref() == Some(input_id.as_str()) {
            if self.mic.take().is_some() {
                self.set_mic(None);
            }
            return;
        }
        if self
            .mic
            .as_ref()
            .is_some_and(|mic| mic.device_id == input_id)
        {
            return;
        }
        let Some(device) = find_input(&self.host, &input_id) else {
            self.report_mic_error("The default microphone is not available.");
            return;
        };
        match self.open_input(&device) {
            Ok((slot, consumer, rate)) => {
                self.mic_generation += 1;
                self.set_mic(Some(MicQueue {
                    consumer,
                    rate,
                    generation: self.mic_generation,
                }));
                self.mic = Some(MicSlot {
                    device_id: input_id,
                    _stream: slot,
                });
                self.mic_error = None;
            }
            Err(error) => self.report_mic_error(&error),
        }
    }

    fn set_mic(&self, mic: Option<MicQueue>) {
        if let Ok(mut routes) = self.routes.lock() {
            routes.mic = mic;
            routes.mic_epoch = routes.mic_epoch.wrapping_add(1);
        }
    }

    fn report_mic_error(&mut self, message: &str) {
        if self.mic_error.as_deref() != Some(message) {
            self.mic_error = Some(message.to_owned());
            self.emit(Event::Error(message.to_owned()));
        }
    }

    fn report_output_error(&mut self, message: String) {
        if self.output_error.as_deref() != Some(message.as_str()) {
            self.output_error = Some(message.clone());
            self.emit(Event::Error(message));
        }
    }

    fn open_input(&self, device: &Device) -> Result<(cpal::Stream, Consumer<f32>, u32), String> {
        let config = input_config(device)?;
        let channels = usize::from(config.channels());
        let rate = config.sample_rate();
        let capacity = 2 * SAMPLE_RATE as usize * CHANNELS;
        let (mut producer, consumer) = RingBuffer::new(capacity);
        let name = device
            .description()
            .ok()
            .map(|description| description.name().to_owned())
            .unwrap_or_else(|| device.to_string());
        let errors = self.errors.clone();
        let error_name = name.clone();
        let stream = device
            .build_input_stream::<f32, _, _>(
                config.config(),
                move |data, _| push_stereo(data, channels, &mut producer),
                move |error| report_stream_error(&errors, "microphone", &error_name, error),
                None,
            )
            .map_err(|error| format!("Could not open the microphone “{name}”: {error}"))?;
        stream
            .play()
            .map_err(|error| format!("Could not start the microphone “{name}”: {error}"))?;
        Ok((stream, consumer, rate))
    }
}

/// A stereo ring buffer between the render thread and one output stream.
#[derive(Default)]
struct Routes {
    call: Option<Producer<f32>>,
    call_epoch: u64,
    local: Option<Producer<f32>>,
    local_epoch: u64,
    /// The call ring plays the inject mix; the local mixer is advanced but not audible.
    shared: bool,
    mic: Option<MicQueue>,
    mic_epoch: u64,
}
struct MicQueue {
    consumer: Consumer<f32>,
    /// The microphone's sample rate; the consumer holds stereo frames at that rate.
    rate: u32,
    generation: u64,
}

/// The route ends taken out for one render tick. They go back afterwards unless the service
/// replaced them meanwhile (the epoch changed), so rendering never holds the `routes` lock.
#[derive(Default)]
struct Taken {
    shared: bool,
    call_present: bool,
    call: Option<(Producer<f32>, u64)>,
    local_present: bool,
    local: Option<(Producer<f32>, u64)>,
    mic: Option<(MicQueue, u64)>,
}

struct Blocks {
    call: Vec<f32>,
    local: Vec<f32>,
    discard: Vec<f32>,
}

impl Blocks {
    fn new() -> Self {
        Self {
            call: vec![0.0; BLOCK_SAMPLES],
            local: vec![0.0; BLOCK_SAMPLES],
            discard: vec![0.0; BLOCK_SAMPLES],
        }
    }
}

/// Whether the stream's ring has room for another block without exceeding the target latency.
fn needs_block(producer: &Producer<f32>) -> bool {
    let occupied = RING_SAMPLES - producer.slots();
    occupied + BLOCK_SAMPLES <= TARGET_SAMPLES
}

fn prefetch_silence(producer: &mut Producer<f32>) {
    let samples = PREFILL_FRAMES * CHANNELS;
    for _ in 0..samples {
        // Can't fail: the ring is much larger than the prefetch.
        if producer.push(0.0).is_err() {
            break;
        }
    }
}

/// Pushes exactly one block; the caller checked there is room.
fn push_block(producer: &mut Producer<f32>, block: &[f32]) {
    for &sample in block {
        let _ = producer.push(sample);
    }
}

/// Renders one tick and fills whichever rings have room. The `routes` lock is only held while
/// taking the route ends out and putting them back.
fn render_tick(
    inject: &mut Render,
    local: &mut Render,
    routes: &Arc<Mutex<Routes>>,
    blocks: &mut Blocks,
    mic_state: &mut MicState,
) {
    let mut taken = Taken::default();
    {
        let mut guard = routes.lock().unwrap_or_else(PoisonError::into_inner);
        let routes = &mut *guard;
        taken.shared = routes.shared;
        taken.call_present = routes.call.is_some();
        if taken.call_present
            && needs_block(routes.call.as_ref().expect("checked"))
            && let Some(producer) = routes.call.take()
        {
            taken.call = Some((producer, routes.call_epoch));
        }
        taken.local_present = routes.local.is_some();
        if !taken.shared
            && taken.local_present
            && needs_block(routes.local.as_ref().expect("checked"))
            && let Some(producer) = routes.local.take()
        {
            taken.local = Some((producer, routes.local_epoch));
        }
        if taken.call.is_some() {
            taken.mic = routes.mic.take().map(|mic| (mic, routes.mic_epoch));
        }
    }

    if taken.shared {
        if let Some((call, _)) = taken.call.as_mut() {
            inject(&mut blocks.call);
            mic_state.add(taken.mic.as_mut().map(|(mic, _)| mic), &mut blocks.call);
            push_block(call, &blocks.call);
        } else if !taken.call_present {
            inject(&mut blocks.discard);
        }
        // The shared device plays the call mix. Keep the local mixer moving (a preview, or a
        // play that raced the switch) without making it audible twice.
        local(&mut blocks.discard);
    } else {
        if let Some((call, _)) = taken.call.as_mut() {
            inject(&mut blocks.call);
            mic_state.add(taken.mic.as_mut().map(|(mic, _)| mic), &mut blocks.call);
            push_block(call, &blocks.call);
        } else if !taken.call_present {
            // The inject mixer must keep running even when it goes nowhere.
            inject(&mut blocks.discard);
        }
        if let Some((producer, _)) = taken.local.as_mut() {
            local(&mut blocks.local);
            push_block(producer, &blocks.local);
        } else if !taken.local_present {
            local(&mut blocks.discard);
        }
    }

    let mut guard = routes.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((call, epoch)) = taken.call
        && guard.call.is_none()
        && guard.call_epoch == epoch
    {
        guard.call = Some(call);
    }
    if let Some((local, epoch)) = taken.local
        && guard.local.is_none()
        && guard.local_epoch == epoch
    {
        guard.local = Some(local);
    }
    if let Some((mic, epoch)) = taken.mic
        && guard.mic.is_none()
        && guard.mic_epoch == epoch
    {
        guard.mic = Some(mic);
    }
}

/// The thread that keeps both mixers running and fills the streams' rings.
fn render_loop(renders: Renders, routes: Arc<Mutex<Routes>>, stop: Arc<AtomicBool>) {
    let Renders {
        mut inject,
        mut local,
    } = renders;
    let mut blocks = Blocks::new();
    let mut mic_state = MicState::default();
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        render_tick(
            &mut inject,
            &mut local,
            &routes,
            &mut blocks,
            &mut mic_state,
        );
        next += RENDER_TICK;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

/// Resamples the captured microphone into the call mix.
#[derive(Default)]
struct MicState {
    generation: Option<u64>,
    resampler: Option<StereoResampler>,
}

impl MicState {
    fn add(&mut self, mic: Option<&mut MicQueue>, out: &mut [f32]) {
        let Some(mic) = mic else {
            return;
        };
        if self.generation != Some(mic.generation) {
            self.generation = Some(mic.generation);
            self.resampler = Some(StereoResampler::new(mic.rate));
        }
        let Some(resampler) = self.resampler.as_mut() else {
            return;
        };
        let consumer = &mut mic.consumer;
        for frame in out.as_chunks_mut::<CHANNELS>().0 {
            let (left, right) = resampler.next(|| pop_stereo(consumer));
            frame[0] = (frame[0] + left).clamp(-1.0, 1.0);
            frame[1] = (frame[1] + right).clamp(-1.0, 1.0);
        }
    }
}

/// Reports permanent stream errors; xruns are transient and route changes are handled by polling.
fn report_stream_error(errors: &Sender<Event>, what: &str, name: &str, error: cpal::Error) {
    if matches!(
        error.kind(),
        cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged
    ) {
        return;
    }
    let _ = errors.send(Event::Error(format!("{what} “{name}”: {error}")));
}

/// The 48 kHz render stream adapted to one output device's rate and channel count. Runs in the
/// device's callback: no allocation, locks or logging.
struct Adapter {
    channels: usize,
    consumer: Consumer<f32>,
    resampler: StereoResampler,
}

impl Adapter {
    fn new(consumer: Consumer<f32>, rate: u32, channels: u16) -> Self {
        Self {
            channels: usize::from(channels),
            consumer,
            resampler: StereoResampler::for_output(rate),
        }
    }

    fn fill(&mut self, data: &mut [f32]) {
        let channels = self.channels;
        if channels == 0 {
            data.fill(0.0);
            return;
        }
        let consumer = &mut self.consumer;
        for frame in data.chunks_exact_mut(channels) {
            let (left, right) = self.resampler.next(|| pop_stereo(consumer));
            match channels {
                0 => {}
                1 => frame[0] = (left + right) * 0.5,
                2 => {
                    frame[0] = left;
                    frame[1] = right;
                }
                _ => {
                    frame[0] = left;
                    frame[1] = right;
                    frame[2..].fill(0.0);
                }
            }
        }
    }
}

/// A configuration with 32-bit float samples at the device's current rate.
fn output_config(device: &Device) -> Result<SupportedStreamConfig, String> {
    let name = device
        .description()
        .ok()
        .map(|description| description.name().to_owned())
        .unwrap_or_else(|| device.to_string());
    let default = device
        .default_output_config()
        .map_err(|error| format!("Could not read the output format of “{name}”: {error}"))?;
    if default.sample_format() == SampleFormat::F32 {
        return Ok(default);
    }
    let rate = default.sample_rate();
    for range in device
        .supported_output_configs()
        .map_err(|error| format!("Could not read the output formats of “{name}”: {error}"))?
    {
        if range.sample_format() == SampleFormat::F32
            && let Some(config) = range.try_with_sample_rate(rate)
        {
            return Ok(config);
        }
    }
    Err(format!("“{name}” does not support 32-bit float output."))
}

fn input_config(device: &Device) -> Result<SupportedStreamConfig, String> {
    let name = device
        .description()
        .ok()
        .map(|description| description.name().to_owned())
        .unwrap_or_else(|| device.to_string());
    let default = device
        .default_input_config()
        .map_err(|error| format!("Could not read the input format of “{name}”: {error}"))?;
    if default.sample_format() == SampleFormat::F32 {
        return Ok(default);
    }
    let rate = default.sample_rate();
    for range in device
        .supported_input_configs()
        .map_err(|error| format!("Could not read the input formats of “{name}”: {error}"))?
    {
        if range.sample_format() == SampleFormat::F32
            && let Some(config) = range.try_with_sample_rate(rate)
        {
            return Ok(config);
        }
    }
    Err(format!("“{name}” does not support 32-bit float input."))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use rtrb::RingBuffer;

    use super::*;

    fn routes(call: Option<Producer<f32>>, local: Option<Producer<f32>>, shared: bool) -> Routes {
        Routes {
            call,
            call_epoch: 0,
            local,
            local_epoch: 0,
            shared,
            mic: None,
            mic_epoch: 0,
        }
    }

    fn samples(consumer: &mut Consumer<f32>) -> Vec<f32> {
        std::iter::from_fn(|| consumer.pop().ok()).collect()
    }

    #[test]
    fn a_tick_fills_both_rings_and_puts_the_routes_back() {
        let (call_producer, mut call_consumer) = RingBuffer::new(RING_SAMPLES);
        let (local_producer, mut local_consumer) = RingBuffer::new(RING_SAMPLES);
        let routes = Arc::new(Mutex::new(routes(
            Some(call_producer),
            Some(local_producer),
            false,
        )));
        let mut inject: Render = Box::new(|out| out.fill(1.0));
        let mut local: Render = Box::new(|out| out.fill(2.0));
        let mut blocks = Blocks::new();
        let mut mic = MicState::default();

        render_tick(&mut inject, &mut local, &routes, &mut blocks, &mut mic);

        let call = samples(&mut call_consumer);
        let local = samples(&mut local_consumer);
        assert_eq!(call.len(), BLOCK_SAMPLES);
        assert_eq!(local.len(), BLOCK_SAMPLES);
        assert!(call.iter().all(|&sample| sample == 1.0));
        assert!(local.iter().all(|&sample| sample == 2.0));
        let routes = routes.lock().expect("not poisoned");
        assert!(routes.call.is_some());
        assert!(routes.local.is_some());
    }

    #[test]
    fn a_shared_tick_plays_the_call_mix_and_discards_the_local_one() {
        let (call_producer, mut call_consumer) = RingBuffer::new(RING_SAMPLES);
        let (local_producer, mut local_consumer) = RingBuffer::new(RING_SAMPLES);
        let routes = Arc::new(Mutex::new(routes(
            Some(call_producer),
            Some(local_producer),
            true,
        )));
        let mut inject: Render = Box::new(|out| out.fill(1.0));
        let local_calls = Arc::new(AtomicUsize::new(0));
        let local_calls_in_callback = Arc::clone(&local_calls);
        let mut local: Render = Box::new(move |_out| {
            local_calls_in_callback.fetch_add(1, Ordering::Relaxed);
        });
        let mut blocks = Blocks::new();
        let mut mic = MicState::default();

        render_tick(&mut inject, &mut local, &routes, &mut blocks, &mut mic);

        assert_eq!(samples(&mut call_consumer).len(), BLOCK_SAMPLES);
        assert!(samples(&mut local_consumer).is_empty());
        assert_eq!(local_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_route_replaced_while_rendering_is_not_put_back() {
        let (old_producer, mut old_consumer) = RingBuffer::new(RING_SAMPLES);
        let (new_producer, mut new_consumer) = RingBuffer::new(RING_SAMPLES);
        let routes = Arc::new(Mutex::new(routes(Some(old_producer), None, false)));
        let handler = Arc::clone(&routes);
        let mut replacement = Some(new_producer);
        let mut inject: Render = Box::new(move |out| {
            out.fill(1.0);
            let mut routes = handler.lock().expect("not poisoned");
            routes.call = replacement.take();
            routes.call_epoch += 1;
        });
        let mut local: Render = Box::new(|_out| {});
        let mut blocks = Blocks::new();
        let mut mic = MicState::default();

        render_tick(&mut inject, &mut local, &routes, &mut blocks, &mut mic);

        assert_eq!(samples(&mut old_consumer).len(), BLOCK_SAMPLES);
        assert!(samples(&mut new_consumer).is_empty());
        let routes = routes.lock().expect("not poisoned");
        assert!(routes.call.is_some());
        assert_eq!(routes.call_epoch, 1);
    }
    fn device(id: &str, name: &str, node_id: u32, virtual_device: bool) -> DeviceInfo {
        DeviceInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            node_id,
            virtual_device,
        }
    }

    #[test]
    fn a_virtual_target_without_a_device_is_an_error() {
        let choice = choose_target(Target::VirtualMic, &[], None);
        assert_eq!(
            choice,
            TargetChoice {
                id: None,
                mix_microphone: false,
                error: Some(NO_VIRTUAL_DEVICE),
            }
        );
    }

    #[test]
    fn a_device_target_resolves_by_node_id() {
        let outputs = [device("blackhole", "BlackHole 2ch", 7, true)];
        let choice = choose_target(Target::Device(7), &outputs, None);
        assert_eq!(choice.id.as_deref(), Some("blackhole"));
        assert!(!choice.mix_microphone);
        assert!(choice.error.is_none());

        let unknown = choose_target(Target::Device(8), &outputs, None);
        assert!(unknown.id.is_none());
        assert!(unknown.error.is_some());
    }

    #[test]
    fn blackhole_wins_over_other_virtual_devices() {
        let outputs = [
            device("teams", "Microsoft Teams Audio", 1, true),
            device("blackhole16", "BlackHole 16ch", 2, true),
            device("blackhole2", "BlackHole 2ch", 3, true),
            device("speakers", "MacBook Pro-Lautsprecher", 4, false),
        ];
        let chosen = preferred_virtual(&outputs).expect("a virtual device");
        assert_eq!(chosen.id, "blackhole2");
        assert!(preferred_virtual(&outputs[3..]).is_none());
    }
}
