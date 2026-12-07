# SoundBoars

A soundboard for Linux and macOS. It plays sounds on your speakers **and** into your voice chats
(Discord, Teams, Mumble, a browser call, …).

On **Linux** it uses PipeWire: pick "SoundBoars Microphone" as the input device in the call app and
it carries your real microphone plus the sounds.

On **macOS** it uses CoreAudio. A virtual audio device (recommended:
[BlackHole 2ch](https://existential.audio/blackhole/), `brew install blackhole-2ch`) appears in
SoundBoars' "Inject into" picker as the **virtual microphone**; select that same device as the
microphone in your call. SoundBoars mixes your default microphone and the sounds into it, and keeps
playing everything locally on your normal output.

## Features

- Folders as tabs: add a folder and its sounds show up as tiles; changes on disk appear live. The
  sounds' settings are saved in the folder, so they sync with it.
- Sounds go into calls through a virtual device that also carries your real microphone. On Linux
  it is "SoundBoars Microphone", created while SoundBoars runs (your real microphone is only opened
  while an app records it); on macOS it is BlackHole (or another loopback driver), with the default
  microphone mixed in while it is the target.
- Alternatively, pick any output device in the "Inject into" picker (on Linux: one app's recording
  stream, which is remembered and relinked when the app restarts). Local playback still goes to
  your default output; selecting the default output itself doesn't double the sound.
- Separate volumes for the call and local playback; local playback can be turned off.
- Non-destructive trimming with a waveform editor, per-sound volume, preview.
- Tiles you can rename, color and drag into your own order; the files on disk stay untouched.
- Categories per tab, shown as collapsible sections or in a pane on the left with the selected
  category's sounds on the right; sounds as tiles or as a list colored like the tiles. Drag a
  sound onto a category to move it there. The search (across all tabs) groups its results by tab
  and category.
- Duplicate a sound to use different parts of one file as separate clips, each with its own
  name, trim, volume, color, hotkey and MIDI binding.
- Delete sounds from the board: a clip of a file with more clips only goes from the board; the
  last one moves the file to the trash (after asking).
- Global hotkeys (XDG GlobalShortcuts portal or X11 on Linux, Carbon hot keys on macOS) and MIDI
  controllers (learn mode, hotplug). Both work while the window is hidden or on another workspace.
- "Stop all" button, hotkey and MIDI binding.
- Import sounds from YouTube or any other site yt-dlp supports, then trim them. Age-restricted or
  members-only videos work with your browser's cookies (see below).
- Record sounds from your microphone, any other input device or what's playing on your speakers
  into a tab's folder as WAV, then trim them.

## Requirements

**Linux**

- PipeWire with WirePlumber.
- For URL import: `yt-dlp`, `ffmpeg` and `ffprobe` on `$PATH` (the button is disabled otherwise).
- For global hotkeys: an XDG desktop portal with GlobalShortcuts (KDE, GNOME, Hyprland, …) or an
  X11 session. The X11 backend can't see key presses while a Wayland window has focus.
- For MIDI: the ALSA sequencer (`/dev/snd/seq`).

Build dependencies (Debian/Ubuntu names): a Rust toolchain, `pkg-config`, `clang`,
`libclang-dev`, `libpipewire-0.3-dev`, `libspa-0.2-dev`, `libasound2-dev`, `libxkbcommon-dev`,
`libwayland-dev`, X11 headers (`libx11-dev`, `libxi-dev`, `libxtst-dev`). `ci/Dockerfile` has the
full list.

**macOS**

- macOS 14.6 or newer (CoreAudio process taps; "what's playing" recording needs them).
- For calls: a virtual audio device such as BlackHole (`brew install blackhole-2ch`). Any output
  device can be the target, but only a loopback device is something a call app can record.
- Microphone permission for the virtual microphone and recording; "System Audio Recording"
  permission for recording what's playing. Grant both when macOS asks (the bundled app in
  `target/SoundBoars.app` keeps the grants; a bare binary inherits the terminal's).
- For URL import: `yt-dlp`, `ffmpeg` and `ffprobe` (`brew install yt-dlp ffmpeg`).

## Using it in calls

**Linux:** start SoundBoars, then select **SoundBoars Microphone** as the microphone/input device
in your call app. The device exists only while SoundBoars runs. The tooltip of the "Inject into"
picker shows which real microphone is mixed in. If sounds get filtered out, turn off the call
app's noise suppression (e.g. Krisp in Discord).

**macOS:** install BlackHole, start SoundBoars and leave **🎤 Virtual microphone** selected — this
entry writes the sounds **and** your default microphone into the virtual device. Then select
**BlackHole 2ch** as the microphone/input device in your call app. Picking BlackHole as a plain
output device in the list sends only the sounds (no microphone). Local playback on your normal
output keeps working either way. If sounds get filtered out, turn off the call app's noise
suppression.

## Build and run

```sh
cargo build --release
./target/release/soundboars
```

On macOS, build a proper `.app` (recommended: the Info.plist carries the microphone/system-audio
usage descriptions and an ad-hoc signature):

```sh
scripts/macos-bundle.sh
open target/SoundBoars.app
```

The settings and the list of tabs live in `~/.config/soundboars/config.toml` on Linux and in
`~/Library/Application Support/me.maxjoehnk.soundboars/config.toml` on macOS (`$SOUNDBOARS_CONFIG`
overrides it). Everything about a tab's sounds (names, colors, trims, volumes, categories, order,
hotkeys and MIDI bindings) lives in a hidden `.soundboars.toml` in its folder, so syncing the folder
between devices (Syncthing, Nextcloud, …) brings the settings along; changes arriving while
SoundBoars runs are picked up. If two devices change the same folder at the same time, the sync tool
decides which version wins. Logs go to stderr; `RUST_LOG=debug` shows more.

## Age-restricted videos

Some videos only download while you're logged in. Choose your browser in **Settings → Cookies from
browser** and yt-dlp reads its cookies (`--cookies-from-browser`). Without a profile it takes the
most recently used one; a profile name or path picks another.

On Linux, a path also works for Firefox forks (e.g. `~/.librewolf/<profile>`) and for Flatpak/Snap
installs of Chromium-based browsers. Chromium-based browsers encrypt their cookies with a key from
the desktop's keyring; yt-dlp picks the keyring from the desktop. Firefox's cookies aren't
encrypted.

On macOS, Safari is available as well. Grant Full Disk Access to **SoundBoars.app** itself (not to
a terminal that starts the binary) to let yt-dlp read Safari's cookie database; the permission
also covers the `yt-dlp`/`ffmpeg` processes SoundBoars spawns.

## Desktop entry and icon (Linux)

Install the `.desktop` file and icon so the desktop (and its shortcut settings, via the portal)
show SoundBoars with its name and icon:

```sh
install -Dm755 target/release/soundboars ~/.local/bin/soundboars
install -Dm644 assets/me.maxjoehnk.soundboars.desktop ~/.local/share/applications/me.maxjoehnk.soundboars.desktop
install -Dm644 assets/me.maxjoehnk.soundboars.svg ~/.local/share/icons/hicolor/scalable/apps/me.maxjoehnk.soundboars.svg
install -Dm644 assets/icon-256.png ~/.local/share/icons/hicolor/256x256/apps/me.maxjoehnk.soundboars.png
```

`Exec=soundboars` expects the binary on `$PATH`.

## Hyprland (Linux)

Hyprland's portal ignores the keys an app asks for, so global shortcuts are bound in your config.
Open "Edit sound" (right-click a tile), click "Add global shortcut" and copy the line it shows,
e.g. (Hyprland ≥ 0.55, Lua config):

```lua
hl.bind("CTRL + F13", hl.dsp.global("me.maxjoehnk.soundboars:play-airhorn"))
hl.bind("CTRL + F12", hl.dsp.global("me.maxjoehnk.soundboars:stop-all"))
```

Older hyprlang configs: `bind = CTRL, F13, global, me.maxjoehnk.soundboars:play-airhorn`.

Dialogs open as their own windows. Settings, Rename sound, New/Rename category, Add sound from
URL, Record sound and Delete sound have a fixed size, which Hyprland floats on its own. "Edit
sound" can be resized; to float it as well:

```lua
hl.window_rule({
  match = {
    class = [[^me\.maxjoehnk\.soundboars$]],
    title = [[^Edit sound.*$]],
  },
  float = true,
})
```

Hyprland 0.53–0.54 (hyprlang):
`windowrule = match:class ^(me\.maxjoehnk\.soundboars)$, match:title ^(Edit sound.*)$, float on`

## Development

```sh
scripts/check.sh                                     # cargo fmt --check + clippy -D warnings
scripts/in-container.sh scripts/check.sh             # the same in the CI container (Linux)
scripts/in-container.sh scripts/test-headless.sh     # all tests, headless (Linux)
cargo test                                           # macOS: the GUI and unit tests; PipeWire tests skip
scripts/macos-bundle.sh debug                        # macOS .app with Info.plist and icon
```

Tests that need PipeWire, D-Bus, X11 or the ALSA sequencer run only in the container
(`ci/Dockerfile`: PipeWire + WirePlumber, D-Bus, Xvfb, ffmpeg, yt-dlp), never against your desktop
session; a plain `cargo test` skips them. On macOS the CoreAudio backend's own device tests are
manual; the GUI tests use fakes. Enable the pre-commit hook with
`git config core.hooksPath .githooks`. `CLAUDE.md` describes the architecture and conventions.

## License

GPL-3.0-only, see `LICENSE`.
