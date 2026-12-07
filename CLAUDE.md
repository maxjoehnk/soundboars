# SoundBoars

A soundboard for Linux and macOS written in Rust. It plays sounds locally **and** gets them into
voice chats: on Linux through PipeWire (a virtual microphone "SoundBoars Microphone" that also
carries the user's real microphone, or straight into an app's recording stream); on macOS through
CoreAudio output devices (a virtual device such as BlackHole that also carries the default
microphone).

- Crate / binary: `soundboars` — display name **SoundBoars**
- App ID (portal, `.desktop`, bundle id, config dirs): `me.maxjoehnk.soundboars`
- Linux + PipeWire (`pipewire` crate) or macOS 14.6+ + CoreAudio (`cpal`). No Windows/PulseAudio-
  only/JACK-only support.

## Decisions (already made — don't re-litigate)

| Area | Decision |
|---|---|
| GUI | `eframe`/`egui` 0.37, egui's default colors and widgets with more room (`app/ui/style.rs`); no custom design system. Dialogs are separate OS windows (deferred viewports); eframe is vendored with one patch (`vendor/README.md`). |
| Injection | **Linux** (`audio::service`, `pipewire`): two modes (`Config::injection`). **Virtual mic** (default): a `support.null-audio-sink` adapter node `soundboars-mic` ("SoundBoars Microphone", `Audio/Source/Virtual`, FL/FR) that call apps pick as their input; `soundboars-inject` and the default source are linked into it with `link-factory`, the mic only while something records it. **App**: `soundboars-inject` is linked straight to the target app's `Stream/Input/Audio` ports. The target is remembered as `(application.process.binary, application.name)` and relinked when the node reappears. **macOS** (`audio::service_macos`, `cpal`): targets are output devices. Selecting a virtual output (BlackHole, Loopback, Soundflower, …) captures the default input and mixes it into the inject path, so a call app can record that device. Selecting the default output uses one shared stream and the controller plays on one mixer only (`Event::SharedTarget`). A saved target stores the CoreAudio `DeviceId` in `SavedTarget::process_binary`. |
| Local playback | Linux: separate `soundboars-local` stream autoconnected to the default sink. macOS: a second output stream on the default output; both streams are fed by a 48 kHz render thread through lock-free rings and resampled by the device callbacks. Each stream mixes independently over shared decoded `Arc<[f32]>` buffers. |
| Hotkeys | `trait HotkeyBackend` with three impls: XDG GlobalShortcuts portal (`ashpd`, Linux), system key grabs (`global-hotkey`: X11 on Linux, Carbon on macOS), off. Backends report capabilities (e.g. Hyprland's portal ignores `preferred_trigger` → UI shows the Hyprland config bind line instead of a record button). macOS records Command as `Super`. |
| MIDI | `midir` (ALSA sequencer on Linux, CoreMIDI on macOS), MIDI-learn mode, `(port name, channel, note/CC)` mapping, hotplug by polling. |
| Library | Folder-based: every added folder is a tab, watched with `notify`. Per-sound metadata (name, color, category, hotkey, MIDI, trim, volume), the tile order and the categories live in the tab folder's `.soundboars.toml` (so syncing the folder between devices syncs them), keyed by path relative to the folder. Tabs have no custom names (the folder's name). A file can be on the board several times as **clips** (config only, the file is never copied); renaming never renames the file. **Categories** are per tab, one per clip (no tags); the board layout (sections / two panes), display (tiles / list) and order (manual / by name / most played, within each category) are global settings. |
| Leveling | Every clip is **auto-leveled** over its trimmed range: EBU R128 integrated loudness (`ebur128`, loudest momentary loudness when the gate leaves no integrated value, e.g. very short sounds, padded to 400 ms) to −14 LUFS, a boost capped at +12 dB and never lifting the sample peak above 0 dBFS (cuts unlimited, silence 0 dB). The gain is stored as `SoundConfig::auto_gain_db` (rounded to 0.1 dB, per clip, re-measured when the trim or file changes); a leveled clip plays `volume × 10^(auto_gain_db/20)`, so `volume` is only the user's offset (the editor calls it "Volume offset"). **Legacy** clips (no stored level, `volume != 1.0`: hand-adjusted before leveling) keep playing at `volume` alone and are marked (⚠) until the user picks "Use auto level" (resets `volume` to 1.0) per clip or per tab (after a confirm). Pending = no level, `volume == 1.0`. Mixed app versions on one synced folder aren't supported (an older app ignores `auto_gain_db` and plays leveled clips at the offset only). |
| Play counts | Every device appends the plays it starts (clicks, hotkeys, MIDI; no previews) to its own log in the tab folder, `.soundboars-plays-<device id>.log` (append-only, never rewritten, so syncing never makes two devices write one file); a clip's count is the sum over all devices' logs. Lines are `<RFC 3339 UTC seconds>\tplay\t<SHA-256 of the file's content>\t<clip id>\t<file name>`: plays belong to the content, so a new file under an old name starts at 0, editing a file resets its count, identical files in one folder share it. Deleted clips' lines stay and are ignored. Clips never take another clip's key: the own clip is id 0 forever, extra clips get random ids, deleting the own clip only hides it. Counts show on tiles/rows with "Show play counts". |
| Trimming | **Non-destructive**: `start_ms`/`end_ms` stored in config, audio files never modified. Waveform = min/max peaks computed in the background. |
| URL import | Spawn `yt-dlp -x --audio-format mp3 …` into the chosen tab folder (via a hidden staging folder), parse progress, then open "Edit sound" (trim editor). |
| Recording | "🎤 Record" dialog → 16-bit 48 kHz stereo WAV (`hound`) in the tab folder, then "Edit sound". Linux: a PipeWire capture stream `soundboars-recorder` (default mic, default sink monitor, or a device). macOS (`record::coreaudio`): a `cpal` input stream; "what's playing" opens an input stream on the default output, which CoreAudio turns into a process tap (macOS 14.6+). |
| Decoding | `symphonia` (no Opus decoder in 0.6!), resample with `rubato` to 48 kHz stereo f32. |
| Config | `serde` + `toml` (`directories`): device settings and the tab list in `$XDG_CONFIG_HOME/soundboars/config.toml` on Linux, `~/Library/Application Support/me.maxjoehnk.soundboars/config.toml` on macOS (`$SOUNDBOARS_CONFIG` overrides); each tab's sounds in `<folder>/.soundboars.toml`. Files are written through a random temp file next to the target; `config.toml` and a `.bak` of a corrupt one are mode 0600 (their directory 0700 when created). |
| Sharing (planned, milestone 9) | Self-hosted `soundboars-hub` in this repo (cargo workspace: app, hub, shared API types crate). axum + SQLite, blobs on a PVC addressed by sha256 (deduplicated; several shared sounds may point to one blob). Single replica on k3s. No users: API keys `sbk_<id>_<secret>` (only the hash is stored), created/listed/revoked with the hub's CLI via `kubectl exec`, with no admin HTTP API. The **original file** is uploaded with name, volume, trim and tags. Color, hotkey and MIDI stay local. Uploaders can delete their own sounds. The app stores the API key in the Secret Service keychain, never in `config.toml`. |

## Code style

- SOLID, SLA (single level of abstraction per function), KISS, YAGNI. Simple over clever.
- Talk to external systems (PipeWire, portal, X11, MIDI, yt-dlp, filesystem) behind small traits so
  logic can be unit-tested with fakes. Don't add a trait with only one impl unless a test needs it.
- No allocation, locking, logging or decoding in real-time audio callbacks.
- `unwrap()`/`expect()` only in tests or with a comment proving it can't fail. Errors: `thiserror`
  in library modules, `anyhow` at the binary edge.
- Match existing patterns in the codebase before inventing new ones.

## Checks (enforced)

- `scripts/check.sh` = `cargo fmt --check` + `cargo clippy --all-targets --all-features -D warnings`.
  It runs as git pre-commit hook (`core.hooksPath = .githooks`), as a Claude Code Stop/SubagentStop
  hook, and in CI. Don't bypass it (`--no-verify`) and don't silence lints with `#[allow]` unless
  there's a written reason next to it.
- Rust files are auto-formatted after every Claude edit (`.claude/hooks/rustfmt-edited.sh`).

## Testing

- Write unit tests next to the code, integration tests in `tests/`, end-to-end tests where feasible
  (GUI via `egui_kittest`, PipeWire via a real daemon in the container, CoreAudio via the real
  devices when a human runs the app).
- **All tests must run headless.** The container in `ci/` provides PipeWire + WirePlumber + D-Bus,
  Xvfb + xdotool, ffmpeg + yt-dlp. CI (GitHub Actions) runs the same container. On macOS the
  PipeWire/D-Bus/X11/ALSA test files are `#![cfg(target_os = "linux")]`, so a plain `cargo test`
  runs the unit and GUI tests only.
- **Never interact with the user's desktop session**: no `hyprctl`, no opening windows on the host
  display, no moving/focusing windows, no creating links/nodes in the host PipeWire graph. Run
  anything that needs a display or audio server inside the container (or with `DISPLAY`/
  `WAYLAND_DISPLAY` unset and a private Xvfb/PipeWire). On macOS, don't add automated tests that
  open the default output, the microphone or a system-audio tap; verify those by running the app.
- Tests that need `/dev/snd/seq` (MIDI) must skip cleanly when it doesn't exist (CI runners).
- Tests must not need network access (serve yt-dlp test media from a local HTTP server).
- Recorders (`tests/common::Recorder`, `pw-record`) need a moment after being linked before audio
  flows; call `wait_until_receiving()` before playing anything short.
- Manual verification against real apps (Discord etc.) is done by the user.

## Running checks and tests

```sh
scripts/check.sh                                  # fmt + clippy; works on Linux and macOS
scripts/in-container.sh scripts/check.sh          # the same in the CI container (Linux)
scripts/in-container.sh scripts/test-headless.sh  # all tests against private D-Bus/PipeWire/WirePlumber/Xvfb
scripts/in-container.sh scripts/test-headless.sh --test pipewire_inject -- --nocapture  # extra args go to cargo test
scripts/in-container.sh scripts/test-headless.sh run cargo run --example play         # any command against those services
cargo test                                        # macOS: unit + GUI tests; Linux-only test files skip
scripts/macos-bundle.sh                           # macOS .app with Info.plist, icon and ad-hoc signature
```

- `in-container.sh` builds the `soundboars-ci` image from `ci/Dockerfile` only if it's missing; after
  changing the Dockerfile run `docker build -t soundboars-ci ci`. Container cargo state lives in
  `.ci-cargo/`, build output shares `target/` with the host.
- `test-headless.sh` refuses to run outside a container and sets `SOUNDBOARS_REQUIRE_PIPEWIRE=1`.
  Tests that create PipeWire nodes/links run only when that variable is `1` (and then fail if
  PipeWire is unreachable); a plain `cargo test` on the host skips them and never touches the
  desktop's audio graph.

## Audio threading

- `audio::AudioEngine` is the app's API (`Send`, every call non-blocking, results as `EngineEvent`s;
  `play_handle()` gives a cloneable `Send + Sync` `PlayHandle` for play/stop-all from other threads).
  It runs an `audio-control` thread owning the `Controller` (sound cache, mixer handles, what's
  playing); everything reaches it as `controller::Message`s on one `mpsc` channel (façade calls,
  PipeWire events, decode results). It polls the mixers every 10 ms only while voices play.
- `audio::PipeWireService` owns a `pipewire` thread running a `MainLoop`; all PipeWire objects
  (`!Send`) live there. Commands go in via `pipewire::channel`, `audio::Event`s go to a callback.
- Two output streams (`audio::output`, `RT_PROCESS`, `node.always-process` so they render while
  unlinked): `soundboars-inject` (linked to the target) and `soundboars-local` (autoconnected).
  The target is `None`, an app node, or the virtual mic (`AudioEngine::use_virtual_mic()`;
  `audio::virtual_mic` creates the node, it lives as long as its proxy). The service also binds the
  sources and the `default` metadata (`default.audio.source`) and reports the mic it mixes in as
  `EngineEvent::Microphone` (`link_plan::choose_microphone`: the default source, else the highest
  `priority.session`, never `soundboars-mic` itself) and the sources one can record from as
  `EngineEvent::Sources`. `link_plan::plan_virtual_mic` always links
  inject → virtual mic and the mic → virtual mic only while the virtual mic has consumers
  (`Graph::has_consumers`; a pavucontrol level meter counts too).
  PipeWire < 1.6.9 can silently stop sending metadata changes to every bound client (a client that
  binds and leaves before the owner's pong leaks `pending` in module-metadata, PipeWire #5445,
  fixed by commit 06de0ed2/b784720b); short-lived `pw-metadata`/`wpctl` calls trigger it. On such
  servers (`graph::may_lose_metadata_updates`, version from the core info) the service re-binds the
  `default` metadata every 2 s while the virtual mic is the target (a new binding always gets the
  current values). The CI container has 1.4.2, so `tests/virtual_mic.rs` exercises this path.
  Each render closure is a `mixer::Mixer` on PipeWire's data thread: commands arrive via an `rtrb`
  ring; ended voices go back (with their `Arc<[f32]>`, so the last `Arc` is never dropped on the RT
  thread) via a second ring. Call volume is applied after the limiter and halved for targets that
  sum both channels into one port (`link_plan::sums_channels`).
- Decoding (`audio::decode`, symphonia + rubato) runs on the `sound-decoder` thread
  (`loader::SoundCache`, a priority queue: `load` jumps ahead of `preload`); `invalidate` drops
  cached sounds and discards queued and in-flight stale decodes. The app preloads every listed
  sound (`AudioEngine::preload`, after every library change) so a click plays right away; the cache
  then `retain`s only those. Decoded audio is f32 48 kHz stereo (~23 MB per minute).
- `PlayRequest`/`Playing` carry a `clip` id besides the path: several clips share one file (and its
  decoded buffer), but retrigger and stop per `(path, clip)`; stopping a file (it changed on disk)
  stops all its clips.
- Levels: `AudioEngine::measure_level(path, clip, trim)` (`Message::MeasureLevel`) decodes through
  the same cache (waiting like waveforms), then hands the trimmed slice to the `level` thread (one
  job at a time; `audio::level::gain_db`, constants `TARGET_LUFS`/`MAX_BOOST_DB`) →
  `EngineEvent::Level { path, clip, trim, gain_db }` (unrounded; echoes the request's trim so stale
  answers can be dropped) or `EngineEvent::LevelFailed` (undecodable sound, no `level` thread).
  `PlayRequest::volume` is already the leveled volume (`SoundConfig::level_volume`), the engine
  knows nothing about levels.
- The dev profile builds dependencies with `opt-level = 3` and the crate with `1` (rubato's generics
  are monomorphized in our crate; unoptimized decoding was far too slow for `cargo run`).
- Previews: `PlayRequest { destination: Destination::Preview, .. }` plays only on the local
  stream (even with "Local" disabled), as one shared sound id with `Restart` retriggering, so a new
  preview replaces the old one; `stop_preview()` stops it. `Playing::destination` tells previews
  apart (the board ignores them). `load_waveform(path)` reuses the decode cache and computes
  `audio::Waveform` (min/max peaks + length) on a short-lived thread → `EngineEvent::Waveform`.
- Node details (app name, binary, media name) are not in registry globals; recording nodes are bound
  and their `info` (PROPS change only) is watched. Links are reconciled against a pure plan
  (`audio::link_plan`) on every graph change; a link lives as long as its proxy (`object.linger = false`).

## macOS backend

- `audio::service_macos::MacAudioService` owns everything CoreAudio on one `coreaudio` thread
  (`cpal::Stream` is not `Send`). A separate `audio-render` thread owns the two mixers and writes
  48 kHz stereo into per-stream `rtrb` rings; it keeps ~83 ms buffered (`TARGET_FRAMES`) and wakes
  every 5 ms. The device callbacks resample to the device's rate and map the stereo mix to its
  channel count (`audio::resample`); the mic capture path is resampled in the render thread.
- Targets are **output devices** (`DeviceInfo`, stable `cpal::DeviceId`). The service emits the
  list as `Event::RecordingApps`, the input devices as `Event::Sources`, and the default input as
  `Event::Microphone`. `link_to`/`use_virtual_mic` select a device; the latter prefers BlackHole
  2ch, else the first virtual one (BlackHole, Loopback, Soundflower, MS Teams Audio, …; cpal's
  device type when set, otherwise its id, name and driver), and reconnects that device after a
  unplug instead of switching to a different loopback. Only the **virtual-microphone entry**
  (`use_virtual_mic`, `mix_mic`) captures the default input and mixes it into the inject ring;
  picking a device in the list just outputs there. The input is skipped if it is the target itself
  (feedback).
- Local playback is a second stream on the default output. If the target **is** the default
  output, one stream plays the **call/inject mix** (`Routes::shared`); the local mixer is still
  rendered (so its voices finish) but not audible, and previews go to the call mixer. The service
  reports `Event::SharedTarget(true)` so the controller sends every play to the inject mixer only.
- Virtual devices have no ports; `audio::target::sums_channels` sees them as stereo. The
  target picker shows devices instead of recording apps; `SavedTarget::process_binary` holds the
  `DeviceId`, and `app::targets::label` hides it on macOS.
- Recording (`record::coreaudio`) uses a `cpal` input stream. "What's playing" opens an input
  stream on the default output, which `cpal` turns into a CoreAudio process tap (macOS 14.6+);
  "any device" uses the device id from `Event::Sources`. The writer thread resamples to 48 kHz and
  writes WAV.
- Permissions: microphone access for recording and for the virtual microphone's default-input
  mix; system-audio access for "what's playing". `scripts/macos-bundle.sh` builds
  `target/SoundBoars.app` with `assets/Info.plist` (`NSMicrophoneUsageDescription`,
  `NSAudioCaptureUsageDescription`) and an icon, ad-hoc signed so the grants stay with the app.
- Hotkeys: `hotkeys::system::SystemBackend` (`global-hotkey`) on both Linux/X11 and macOS/Carbon.
  MIDI: the same `midir` service, CoreMIDI on macOS.

## App architecture

- `config` (`Config`, `ConfigStore`): in memory one `Config`; on disk (`config/files.rs`)
  `config.toml` (`ConfigFile`: injection, settings, target, `tabs` = `TabFile { path, collapsed
  (category names), uncategorized_collapsed }`) plus one `FOLDER_FILE` (`.soundboars.toml`,
  `FolderFile { categories (names), order, sounds }`) per tab folder, which syncs with the folder.
  Every struct `#[serde(default)]` (new fields must have defaults; unknown fields are ignored).
  `config/store.rs`: `ConfigStore` remembers each folder file as last read/written (`synced`,
  canonical text) and writes only folder files whose data changed and that it has read (never one
  it couldn't read); a folder that doesn't exist or can't be written keeps its data in
  `TabFile`'s `sounds`/`order`/`categories` (the old single-file format, which still loads) and the
  error is shown (once). Loading: the folder file wins, `config.toml`'s data only fills in missing
  sounds/categories (and the order if it has none); `App::new` saves right away if anything isn't
  in its folder file yet (migration). `load_tab` reads an added folder's existing file. The
  watcher's events for `.soundboars.toml*` (`config::is_folder_file`) never reach the library:
  `App::folder_file_changed` → `reload_folder` (`None` for our own writes, equal text) →
  `FolderFile::apply_to` (keeps the collapsed state), then hotkeys/triggers resync. Concurrent edits
  on two devices: the sync tool decides, no merging. Per-sound data: `tabs[i].sounds["<file>"]`
  (`SoundConfig`, keyed by path relative to the tab folder): `name` (shown instead of the file
  name), `color` (`color::TileColor`: a preset name like `"red"` or `"#ff8800"`; invalid values are
  dropped with a warning), `category` (a name from its tab's `categories`; unknown names count as
  uncategorized), volume (the offset to `auto_gain_db` once leveled), `auto_gain_db` (skipped when
  `None`; `level_state()` → `LevelState::{Pending, Leveled(dB), Legacy}`, `level_volume()`,
  `round_gain`), trim, hotkey, MIDI, and `clips` (`ClipConfig { id ≥ 1,
  #[serde(flatten)] config }`: more clips of the same file; nested clips and bad ids are dropped
  on load) and `own_clip_deleted` (skipped when false: the own clip was deleted while the file
  had more clips; `with_clips` skips it unless there are no others); hotkey, shortcut id and MIDI
  sync too. `tabs[i].order` is the dragged tile order as `ClipKey`s (`"Airhorn.wav"`,
  `"Airhorn.wav#2"`), empty = by name. `tabs[i].categories` (`CategoryConfig { name, collapsed }`,
  blank/repeated names dropped on load) and `tabs[i].uncategorized_collapsed`;
  `settings.board_layout` (`sections`/`two-panes`), `settings.board_display`
  (`tiles`/`list`), `settings.board_order` (`manual`/`name`/`plays`) and
  `settings.show_play_counts`. `[device] id, host` in `config.toml` (never
  synced) names this device's play log (`plays::device::ensure`: a new random id when missing,
  invalid or made on another host, so a copied config doesn't make two machines write one log).
  `$SOUNDBOARS_CONFIG` overrides the path.
- `library`: tab = one folder, non-recursive, sorted by name; `watch::FolderWatcher` (impl
  `NotifyWatcher`) reports `FolderEvent::{Listing, Contents}`. `durations::DurationProbe` measures
  every listed sound once on a background thread (`audio::decode::probe_duration`: container frame
  count, full decode as fallback); tiles show the trimmed length (`SoundConfig::trimmed_length`).
- `app`: `App` owns `AppState` (pure, unit-tested logic: visible clips, play requests, progress)
  plus `Services` (`AudioBackend` = `AudioEngine` or a fake, `FolderWatcher`, `FolderPicker`,
  `ConfigStore`, `Downloader`, `Recorder`, `HotkeyBackends`, `MidiInput`, `library::trash::Trash`). `App::new(services, ctx)` starts
  the background threads with `ctx.request_repaint` as their wake-up. `AppWindows(Arc<Mutex<App>>)`
  is the `eframe::App`: the main window and every open dialog are drawn in passes of their own over
  the shared `App` (`App::frame(ui, View)`: `poll()` services → `ui::draw(&AppState, view) ->
  Vec<Action>` → `apply()` → close a dialog's window once it's gone → save config when dirty and no
  pointer button is held). The root pass must not hold the lock while showing dialogs (kittest
  draws embedded dialogs inline). UI code (`app/ui/*`) only reads state and emits `Action`s; it never mutates state or
  calls services. Settings go through `Action::ChangeSetting(Setting)`. `app::targets::Targets`
  decides auto-relinking.
- Hotkeys and MIDI triggers don't go through the frame loop (a hidden Wayland window may get no
  frames): `app::triggers::Dispatcher` runs a `triggers` thread that receives `Trigger::{Hotkey(id),
  Midi(..)}` from the hotkey `EventSink` and the MIDI `on_trigger` callback, resolves them against a
  `TriggerTable` (`Arc<RwLock<…>>`) and calls `AudioBackend::player()` (`Player`: play/stop all)
  directly, then wakes the UI. `AppState::trigger_table()` (pure, unit-tested) maps shortcut ids and
  MIDI bindings to resolved `PlayRequest`s or StopAll; the app rebuilds it after every `apply` and
  `poll`. While a MIDI binding is learned, MIDI triggers go back to the UI (`Dispatcher::learned`);
  while a hotkey is recorded, global shortcut presses do nothing.
- Clips (`app/clips.rs`): a board tile is a `ClipId { path, clip }` (0 = the file's own clip, its
  `SoundConfig`; more clips in `SoundConfig::clips`). Everything that identifies a board sound uses
  it (actions, play requests, progress, editor, hotkey/MIDI targets); things about the file stay
  path-based (decode cache, preload, durations, waveform, folder events). "Duplicate" adds a clip
  with the source's name (numbered), color, volume and trim but no triggers, and opens it in the
  editor; it stays only if the editor is saved (`SoundEditor::unsaved_copy`). Extra clips get a
  random unused id (`SoundConfig::next_clip_id`), and no clip ever takes another one's id, so its
  plays stay its own. "🗑 Delete…" (every clip) asks in the "Delete sound" window
  (`app/delete.rs`, `ui/delete.rs`; always, Esc/close cancels): a clip of a file with more clips
  only leaves the config (`AppState::delete_clip`; the file's own clip is reset and marked
  `own_clip_deleted`, the other clips keep their ids); the last clip moves the file to the desktop
  trash (`library::trash::SystemTrash`, the `trash` crate; a fake in tests) and drops its config
  and order entries (`forget_file`). A failed trash shows the error and changes nothing.
  `clips_of` reads the file's entry directly (`sound_config(clip 0)` is `None` for a hidden own
  clip). A clip's display name is its `name`, else `AppState::default_name`: the file stem,
  numbered by position among the file's clips (`"<stem> (2)"`; the editor and rename dialog get it
  passed in); search matches display names and file stems.
- Look (`ui/style.rs`, applied to both themes in `App::new`): egui's default visuals plus more
  spacing (item spacing 10×8, button padding 10×5, 26 px widgets, 13.5 px body text, 3 px corners),
  text fields a step lighter than egui's near-black (`text_edit_bg_color`, also the waveform
  background) with a faint resting outline (`widgets.inactive.bg_stroke` = the button fill in dark
  mode, so buttons don't change there), brighter labels. Panels use `style::bar_frame` /
  `style::content_frame` / `style::pane_frame` (12 px margins). egui 0.37's per-widget `StyleProvider`s need its
  `experimental` feature, so styling stays on `Style`/`Visuals`.
- Board (`ui/board.rs`): picks what to show. **Sections** layout: `AppState::sections()`, one
  collapsible section per category (empty ones too, as drop targets), then "Uncategorized" if it
  has clips; a tab without categories is one section without a header (looks like before), and
  "➕ Category" follows. **Two panes**: `ui/category_pane.rs` is a fixed 200 px `Panel::left`
  ("All", the categories, "Uncategorized", with counts; `AppState::pane()`, kept per tab folder in
  `AppState::panes`, not saved), the board shows `pane_clips()`. **Searching** (both layouts, no
  pane): `search_sections()`, the results of all tabs in non-collapsible sections titled
  `Tab · Category` (just `Tab` without categories). Logic in `app/categories.rs` (pure,
  unit-tested: `Group`, `Pane`, `Section`, add/rename/move/delete/collapse, `name_problem`).
- Clips are drawn by `ui/clip_widget.rs::show` (click plays, `ui/clip_menu.rs`, hover text, drag
  and drop, `Look`) with a `Shape` (size, axis, paint fn): `ui/tiles.rs` paints hand-made 180×90
  tiles in equal columns (no `egui::Grid`/`Button`): the name centered at the largest of
  20/17/14/12 px that fits (≤ 3 rows, then "…"), a dim footer with `AppState::length_label` left
  and `play_label` (`▶ 12`, while shown) + `trigger_label` right; `ui/sound_list.rs` paints
  full-width 30 px rows filled with the tile color (name left, length, play count (a column only
  while shown) and triggers in columns on the right). Both: the progress bar at the
  bottom, accessible label `"<name>\n<subtitle>"`. Colors: `app/colors.rs` + `ui/tile_color.rs`
  (theme-tuned preset fills, black/white text by contrast, swatch pickers). Order: `app/order.rs`
  (`arrange`, move, insert after; entries of missing files are kept). `settings.board_order`
  (`BoardOrder::{Manual, Name, Plays}`, the "Order:" dropdown) is applied by
  `AppState::sort_clips` in `tab_clips` and `search_results`: Manual = the dragged order, Name =
  display name ignoring case, Plays = `play_count` descending, then by name; the dragged order stays
  saved for Manual. Clips are dragged onto each other (before/after by pointer half along the
  axis), not while searching, and reorder only in Manual; one category's order is the tab's order
  filtered. In the sections layout a clip dropped onto a clip of another category
  also joins it (`SetCategory` before `MoveClip`); dropping onto a section header or pane entry
  (`ui/sections.rs::drop_target`) only sets the category; outside Manual a drop onto a clip only
  sets the category too.
  Clip menu (`ui::clip_menu`): Edit…, Rename…, Duplicate, Delete…, Category ▸ (the tab's
  categories, Uncategorized, ➕ New category… which takes the clip along), color swatches + custom
  color. Category menu (`ui::sections::category_menu`, on a header's right-click and
  "…" button, and a pane entry's right-click): Rename…, Move up/down, Delete category (its sounds
  become uncategorized). Duplicates keep the category.
- Top bar (`ui/top_bar.rs`): one row with the title, the tabs and "➕ Folder" (in a sideways
  scroll area that gets the room left), the view switches ("Sections | Two panes", "Tiles |
  List", `Setting::BoardLayout`/`BoardDisplay`), "Add from URL", "🎤 Record" and Settings; below it
  the search in larger text, as wide as the row minus the "Order:" dropdown at its right
  (`Setting::BoardOrder`; it isn't in the first row, which needs its room for the tabs). Bottom bar (`ui/bottom_bar.rs`): the "Inject into:"
  picker (its tooltip names the mixed-in microphone), Stop all, what's playing (truncated to the
  room left), the local and call volumes.
- Dialogs are OS windows: `ui::dialog::Dialog { view, title, size, resizable }.show(ctx, |ui| …)`
  opens a deferred viewport (app ID + icon set) drawn in its own pass via `App::frame(ui, view)`,
  so it keeps working while the main window is hidden (Wayland draws no hidden windows). Each
  dialog module has `dialog(&AppState) -> Option<Dialog>` and `body(ui, state, actions)`; the
  window's close button arrives as `dialog::close_requested(ui)` — treat it as Cancel. When a
  dialog's state goes away, `close_if_gone` closes its window from its own pass (needs the eframe
  patch). Non-resizable dialogs (Settings, Rename sound, New/Rename category, Add sound from URL,
  Record sound, Delete sound, Use auto level) get min = max size, which makes Hyprland/sway float them, and scroll content that doesn't fit;
  "Edit sound" stays resizable. Kittest embeds viewports as `egui::Window`s (a dialog's title is its label there).
  Adjust `size` when adding content. Opening a *new* dialog still needs a main-window pass.
- Auto level (`app/level.rs`, pure `AppState` logic, unit-tested): `Levels` tracks requests per
  `(ClipId, trim)` with an `outstanding` count (a file change marks them `stale` and asks again;
  stale/trim-mismatched answers are dropped), a purpose (`Store` writes `auto_gain_db` rounded and
  marks the config dirty; `Display` only keeps the number for legacy clips, "would be +x dB") and a
  `done` outcome (`Stored`/`Displayed`/`Failed`) per clip so nothing is measured twice. `App`
  calls `request_levels` after every `apply`, in `library_changed` and in `folder_file_changed`
  (not without an audio engine) and feeds `EngineEvent::Level`/`LevelFailed` back. `awaiting`
  (per `ClipId`, whatever the trim) holds clips whose next level is stored whatever their volume:
  set by every `Store` request and by `await_level` (`use_auto_level`, or saving the editor after
  its "Use auto level"), cleared when a level is stored, the current trim's measurement fails or
  the clip/file is deleted; such a clip counts as pending (`level_state`) and is requested as
  `Store` for any new trim, so a clip saved with a new trim and volume before its first level
  lands still gets leveled. `level_label` ("Auto level: +3.2 dB" / "measuring…" / "no audio
  engine" / "couldn't measure the sound" / "Not leveled (would be …)"), `editor_level_label`
  (after the editor's "Use auto level": "Auto level: +3.2 dB once saved" from the display level),
  `level_hover` (tile hover text) and `use_auto_level` (legacy only: volume 1.0, drops the
  display level, switches the request to `Store`). Legacy tiles show ⚠ before their triggers and
  the clip menu offers "Use auto level"; the editor's volume section shows the label and, for
  legacy clips, a button (`EditorAction::UseAutoLevel` sets `SoundEditor::use_auto_level`: the
  slider stays "Volume offset:" whatever it's moved to, previews play with the stored level, else
  after "Use auto level" with the display level; saving never touches `auto_gain_db`). The tab's
  context menu has "Use auto level for all marked sounds…" → `LevelAllDialog { tab }`
  (`ui/level_all.rs`, "Use auto level"/"Cancel" buttons = `LevelAllAction::{Confirm, Close}`;
  Esc/close cancels; `legacy_clips(tab)`). Duplicates copy `auto_gain_db`.
- "Rename sound" (`app/rename.rs` state, `app/ui/rename.rs`): opened by `Action::RenameSound(clip)`
  (tile menu); name field focused, Enter saves, Esc/close cancels. A blank name or the clip's
  default name is saved as no name (`clips::saved_name`, shared with the editor).
- "New category" / "Rename category" (`app/category_dialog.rs` state, `app/ui/category_dialog.rs`):
  opened by `Action::NewCategory(Option<ClipId>)` (the tab of that clip, else the selected one) and
  `Action::RenameCategory(name)`; Save is disabled while `name_problem` says why (blank, taken,
  "Uncategorized"); Enter saves, Esc/close cancels. Removing a tab closes it (it names its tab by
  index).
- "Edit sound" (`app/sound_editor.rs` state/logic, `app/ui/sound_editor.rs` drawing): opened by
  `Action::EditSound(clip)` (tile context menu; rescans the folder if the file isn't listed yet),
  edits a copy (`AppState::editor`) via `Action::Editor(EditorAction)`, Save writes it into the
  clip's `SoundConfig` with `SoundEditor::apply_to`. Its title stays `Edit sound – <file name>`.
  **Extension point:** `ui::sound_editor::sections` calls one function per section
  (`name_section`, `trim_section`, `volume_section`, `color_section`, `hotkey_section`,
  `midi_section`); a new section adds one call there plus its own file, its fields to
  `SoundEditor` (+ `open`/`apply_to`) and may emit its own `Action`s. Tile context menu items go
  into `ui::board::context_menu`.
- New features: add an `Action` variant + `apply` arm, a module under `app/` for logic, and a file
  under `app/ui/` for drawing; keep edits to shared files (`app/mod.rs`, `app/ui/mod.rs`,
  `config.rs`) to small, additive insertions.
- GUI tests: `tests/gui.rs` (`egui_kittest`, fakes, AccessKit queries — every widget needs an
  accessible name or kittest fails). `Setup::start` waits until the MIDI service (its own thread)
  has reported, or its late wake-up would land in the middle of a test and break `harness.run()`'s
  step limit on a busy machine; do the same for any new startup background event. `tests/app_smoke.rs` runs the real binary on the container's
  Xvfb (wgpu on Mesa lavapipe). Icons in labels come from egui's bundled emoji fonts
  (`egui/monochrome_emoji_fonts`); kittest panics on glyphs no bundled font has.

## Hotkeys

- `hotkeys` (library side): `Hotkey` (egui `Key` + Ctrl/Alt/Shift/Super) is stored in the config
  in one canonical format, `Ctrl+Alt+Shift+Super+<egui key name>` (e.g. `Ctrl+Shift+F13`); an
  invalid one is dropped with a warning instead of rejecting the file. Only keys with an X11
  keysym (`hotkey::keysym`) can be hotkeys; it also yields the XDG `preferred_trigger`
  (`CTRL+SHIFT+F13`) and Hyprland key (`CTRL + SHIFT + F13`) formats. egui doesn't report Super on
  Linux, so Super can only be typed into the config there; on macOS Command is recorded as Super.
- `trait HotkeyBackend { register(&[Binding]), capabilities() }`: `register` replaces the whole set.
  Events (`Pressed(id)`, `Released(id)`, `Error`) go to an `EventSink` (a callback, called on the
  backend's thread). Backends: `portal::PortalBackend` (Linux, ashpd on a `hotkey-portal` thread
  with `zbus::block_on`; one session per registration, since a session binds only once; registers
  the host app ID first) and `system::SystemBackend` (`global-hotkey`: X11 on Linux, Carbon on
  macOS; one process-wide event handler, so only one may exist; needs `$DISPLAY` on Linux).
  `Capabilities { assign_in_app, bind_hint }`: `portal::capabilities_for($XDG_CURRENT_DESKTOP)`
  gives Hyprland `BindHint::Hyprland`, whose `snippet` is the Lua bind line
  `hl.bind("CTRL + F13", hl.dsp.global("me.maxjoehnk.soundboars:<id>"))` (Hyprland ≥ 0.55; older
  hyprlang configs: `bind = CTRL, F13, global, me.maxjoehnk.soundboars:<id>`).
- Bindings (`app::hotkeys::bindings`): every clip whose `SoundConfig::shortcut_id` is set (the X11
  backend skips those without `hotkey`; the description is "Play <clip's display name>"), plus
  `stop-all` (`Settings::stop_all_hotkey`). Shortcut ids are `play-<slug of the file name>` (extra
  clips too) made unique across all clips with `-2`, `-3`…, assigned when a hotkey is
  recorded or (Hyprland) "Add global shortcut" is clicked, and never changed afterwards (users
  type them into their compositor config); removing and re-adding keeps the saved id.
- `app::hotkeys::Hotkeys` owns the backend: `App::apply` ends with `sync_hotkeys()`, which restarts
  the backend when `AppState::hotkey_backend()` (setting, else portal on Wayland / X11) changed and
  re-registers when the binding set changed. Its sink sends presses to the `triggers` thread and
  errors to the UI.
- UI: `ui::hotkey_section` (editor section; `recorder` and `bind_hint` widgets are reused by the
  settings for "Stop all"). Recording takes the next key press with a hotkey key from the
  window's input (logical key, physical as fallback); Esc cancels.
- Tests: `tests/portal_hotkeys.rs` runs a zbus mock of the portal on the container's session bus;
  `tests/x11_hotkeys.rs` presses keys with `xdotool` on Xvfb (no F13+ in its keymap). Both are
  gated like the PipeWire tests.

## MIDI

- `midi::MidiService` runs a `midi` thread around a `MidiInput` (`MidirInput` = ALSA sequencer on
  Linux, CoreMIDI on macOS, via `midir`; one client for listing plus one per connection; fakes in
  tests). It follows `Settings::midi_input` (`MidiDevice::{Off, All, Port(name)}`, default `Off`)
  and polls the port list every `HOTPLUG_POLL` (2 s); `midi::hotplug::plan` (pure) says what to
  connect/drop. Ports are matched by their stable name (the name without the ALSA `client:port`
  address on Linux; the native name on macOS,
  `stable_port_name`). Triggers go to the `on_trigger` callback on the receiving MIDI thread;
  `MidiEvent::{Ports, Connected, Error}` are polled by the UI (`wake` after each). Errors are
  reported once until the same thing worked again.
- `midi::message::Parser` (one per port): Note On with velocity > 0 triggers; CCs trigger on the
  rising edge across 64, tracked per channel + CC; everything else is ignored. Channels are 1–16.
- `MidiBinding { port: Option<String>, channel, control }` on `SoundConfig::midi` (per clip) and
  `Settings::midi_stop_all`; `port: None` matches any port ("Any device" in the editor). It's the
  one config struct without `#[serde(default)]` (a binding without channel/control means nothing).
- App side (`app/midi.rs`): `MidiState::learning` captures the next trigger instead of acting on
  it (`Action::Midi(MidiAction::Learn(..))`; closing the window or Esc cancels). Otherwise the
  `triggers` thread plays it (see App architecture). UI: `ui/midi_section.rs` (editor section, settings rows, shared learn widget).
- `tests/midi_alsa.rs` needs `/dev/snd/seq` and runs only inside the container; it skips otherwise.
  The kernel sequencer isn't namespaced, so `in-container.sh` passes the host's through only with
  `SOUNDBOARS_HOST_MIDI=1` (the test then only touches its own virtual port). Agents: don't set it.

## Play counts

- `plays::format`: `FileHash` (SHA-256, lowercase hex), `PlayRecord { at, hash, clip }`,
  `format_line`/`parse_line`/`parse_log` (unparseable lines are skipped: torn lines, newer event
  types), `log_file_name`, `is_log_file` (exactly `.soundboars-plays-<8 hex>.log`, so sync
  conflict copies don't count twice) and `is_plays_file` (any `.soundboars-plays-*`).
- `plays::log::PlayLog` runs a `plays` thread that owns hashing (cached by length + mtime) and all
  log I/O: `PlayLogger::played(path, clip)` (cloneable, from any thread; the time is taken there,
  whole seconds) appends to `<folder>/<own log>` with `O_APPEND` and reports `PlayEvent::Logged`
  (also when writing failed: the count goes up for the session; `Failed` once until a write
  works). `hash_sounds(paths)` → `Hashed`, `load(folder)` / `reload(log)` → `Loaded` (a gone log has no
  plays). It calls `wake` after every event. A play of a file that can't be read is dropped.
- App side: `App::play` (clicks, only with audio) and the `triggers` thread (`Dispatcher::start`
  gets the logger; only with a player) log plays where they're started, so hotkey plays are
  written while the window gets no frames. `App::watch` loads a folder's logs; `library_changed`
  hashes the listed sounds (the thread reports a hash only when it changed; the app keeps a
  file's old hash until then). Watcher events for
  `is_plays_file` never reach the library (our own appends would rescan it): another device's log
  is reloaded, ours is ignored. `app/plays.rs::Plays` (pure) keeps hashes, logs and counts per
  folder; `AppState::play_count` / `play_label`.
- Tests: `plays::*` unit tests on temp dirs; GUI tests write distinct bytes into the fixture's
  sounds (the fixture's files are all empty, so they'd share a hash and their plays).

## URL import

- `import::Downloader` (in `Services`; one download at a time, polled per frame → `DownloadEvent::
  {Progress(Stage), Done(path), Failed(message)}`); impl `import::ytdlp::YtDlp`, fakes in tests.
  `YtDlp::new()` checks `$PATH` for `yt-dlp`, `ffmpeg`, `ffprobe` once; if any is missing, the
  "🔗 Add from URL" button is disabled with the reason as tooltip (`AppState::url_import_unavailable`).
- yt-dlp runs without a shell (`ytdlp::command`, args pinned by a unit test): `--ignore-config`,
  `--no-playlist`, `-x --audio-format mp3`, `--windows-filenames --trim-filenames 120`,
  `--no-overwrites`, output `%(title)s.%(ext)s`. Progress comes from our own `--progress-template`
  / `--print post_process:` / `--print after_move:%(filepath)s` lines on stdout; the error message
  is yt-dlp's `ERROR:` lines (else its last stderr lines).
- Cookies (age-restricted/members-only videos): `--ignore-config` means the user's yt-dlp config
  can't supply them, so `Settings::cookies_from_browser: Option<import::BrowserCookies { browser,
  profile }>` (`[settings.cookies_from_browser]`, `browser` = yt-dlp's name, `profile` optional;
  lenient: an unknown browser is dropped with a warning, a blank profile is `None`) adds
  `--cookies-from-browser <browser>[:<profile>]` after `--no-overwrites`. `App` passes it from the
  config to `Downloader::start(url, folder, cookies)` when a download starts. No `+KEYRING` or
  `::CONTAINER`; yt-dlp's errors (no cookie DB, keyring) arrive as its `ERROR:` lines. Settings
  rows "Cookies from browser:" (combo: Off + `Browser::ALL`, no Safari) and "Profile:" (disabled
  while Off) in `ui/settings.rs`.
- It works in a hidden staging folder inside the tab folder (`--paths temp:…/.soundboars-download-*`,
  a `TempDir`), so `.part`/intermediate files never show up as sounds and the finished MP3 arrives
  by rename. Cancel (or dropping `YtDlp`) kills yt-dlp's process group (incl. ffmpeg) and removes
  the staging folder. A file with the same name is kept, not overwritten; yt-dlp reports it as done,
  so the editor opens the existing file.
- Dialog: `app/url_import.rs` (state, URL check: http(s) with a host) + `app/ui/url_import.rs`.
  **Closing it (Cancel or the window's close button) cancels a running download.** Without tabs it
  offers "➕ Add folder". On `Done` it closes, selects the file's tab and runs `Action::EditSound`.
- Tests: `tests/url_import.rs` runs the real yt-dlp against an HTTP server inside the test on
  127.0.0.1 (no network; container only); GUI tests use a fake downloader. The animated progress
  bar never lets kittest settle, so those tests use `run_steps`.

## Recording

- `record::Recorder` (in `Services`; one recording at a time, polled per frame → `RecordEvent::
  {Progress { level, length }, Done(path), Failed(message)}`, no wake-up: the app repaints every
  50 ms while the dialog is busy); impl `record::pipewire::PipeWireRecorder` on Linux and
  `record::coreaudio::CoreAudioRecorder` on macOS (`record::SystemRecorder`), fakes in tests.
  `RecordSource::{DefaultMicrophone, WhatsPlaying, Device { name, description }}`.
- `CoreAudioRecorder` opens a `cpal` input stream (default mic, a device id from
  `Event::Sources`, or — for what's playing — the default output, which `cpal` turns into a
  CoreAudio process tap). Its callback copies stereo frames into a ring; a 50 ms writer resamples
  to 48 kHz, writes 16-bit WAV and reports peak/length. It needs microphone or system-audio
  permission; the bundle's Info.plist carries the usage descriptions.
- `PipeWireRecorder` runs a `recorder` thread per recording with its own `MainLoop` and a capture
  stream `soundboars-recorder` (`audio::RECORDER_NODE_NAME`, F32 stereo 48 kHz, `AUTOCONNECT`;
  `stream.capture.sink = true` for what's playing, `target.object = <node.name>` for a device).
  The RT callback only copies whole frames into an `rtrb` ring (2 s); a 50 ms timer writes them as
  16-bit WAV (`hound`) and reports the peak and length. It writes into a hidden staging file next
  to the target (`.soundboars-recording-<name>.wav`, ignored by the library) and renames it on
  Stop; cancel (or drop) removes it. Recordings stop by themselves after `record::MAX_LENGTH`
  (10 min). Nothing recorded (no audio ever arrived) is an error, not an empty file.
- `Graph::recording_apps` skips `soundboars-recorder`, so a recording never shows up in "Inject
  into". The PipeWire service also reports `Event::Sources` (all sources but the virtual mic;
  `EngineEvent::Sources` → `AppState::input_devices`) for the dialog's source picker.
- Dialog: `app/recording.rs` (`RecordDialog`: tab, source, name, `RecordStatus::{Idle, Recording,
  Saving, Failed}`; `record::new_file` picks `<name>.wav`, numbered `<name> (2).wav` if taken,
  blank → "Recording") + `app/ui/record.rs` (source/name/tab grid, the time and a dB level meter
  from −60 dBFS, ⏺ Record / ⏹ Stop / ⟳ Try again). **Closing it (Cancel or the window's close
  button) drops a running recording**; removing its tab closes it too. Without tabs it offers
  "➕ Add folder". On `Done` it closes, selects the file's tab and runs `Action::EditSound`.
- Tests: `tests/recorder.rs` (container only) records a fake `pw-cat` microphone and the sink
  monitor and checks the WAV's tone, and that cancelling leaves no file; GUI tests use a fake
  recorder (`run_steps`, like the URL import).

## Tiling window managers

winit 0.30 never sets an `xdg_toplevel` parent on Wayland, so tiling compositors don't know our
dialogs are dialogs. Hyprland (`suggestsFloat = parent || min size == max size`, checked in
0.57.2's source) and sway float fixed-size windows, so the non-resizable dialogs (Settings, Rename
sound, New/Rename category, Add sound from URL, Record sound, Delete sound, Use auto level) float on their own (verified on a headless sway). "Edit sound" is
resizable and needs a rule by app ID (`me.maxjoehnk.soundboars`) and initial title. Hyprland ≥ 0.55
(Lua config, [wiki](https://wiki.hypr.land/0.57.0/configuring/core/rules/window-rules/); RE2
regex):

```lua
hl.window_rule({
  match = {
    class = [[^me\.maxjoehnk\.soundboars$]],
    title = [[^Edit sound.*$]],
  },
  float = true,
})
```

Hyprland 0.53–0.54 (hyprlang): `windowrule = match:class ^(me\.maxjoehnk\.soundboars)$, match:title ^(Edit sound.*)$, float on`

## Milestones

| # | Milestone | Status |
|---|---|---|
| 1 | Docker/CI harness + spike: inject stream, list recording apps, link into one; portal shortcut registration | done |
| 2 | Audio engine: decoding + cache, both streams, voices, retrigger modes, volumes, limiter | done |
| 3 | App UI: folder tabs, `notify`, config, target picker with auto-relink | done |
| 4 | Hotkeys: trait, portal backend (with Hyprland bind hints), X11 backend | done |
| 5 | MIDI: midir, learn mode, hotplug | done |
| 6 | Trim editor: waveform peaks, non-destructive trim, preview | done |
| 7 | URL import: yt-dlp runner, progress, errors → trim editor | done |
| 8 | Polish: tray, multi-target, Opus, export trimmed copy | later |
| 9 | Sound sharing: `soundboars-hub` server (axum + SQLite, k3s), API keys via its CLI, browse/preview/add/upload/delete in the app | planned |
