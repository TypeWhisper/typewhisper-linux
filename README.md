# TypeWhisper for Linux

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

A native Linux app for TypeWhisper: dictate into any app with a global shortcut,
with local or cloud speech models, and transform the text with workflows. It is
written in Rust with GTK 4 and libadwaita and uses the XDG desktop portals, so it
runs on GNOME and KDE Plasma under Wayland and inside Flatpak.

**Status: early development.** The app dictates: hold or tap a global shortcut,
speak, and a local speech engine transcribes on the CPU and pastes the text into
the focused app. The engines are NVIDIA Parakeet, the default, with Parakeet Ultra
and TDT v3, and OpenAI Whisper through whisper.cpp, with the model sizes of the
Windows app. Workflows can rework
the text with a language model from a plugin, such as a local server through the
OpenAI Compatible plugin. The groundwork comes from a [platform spike](docs/spike-2026-11.md) on GNOME 51 and
Plasma 6.8.

After a dictation, the text is pasted into the focused app, put on the clipboard,
or shown in a window to edit and copy, as in the Windows app. Pasting can be
limited to the field that had the focus when the recording began. Wayland lets no
app give the focus back to another, so when a different field or window has it by
then, the text opens in that window instead.

Terminals get Ctrl+Shift+V instead of Ctrl+V. The app recognizes them through
AT-SPI and through the app that the desktop reports as focused: the GNOME Shell
extension reports it on GNOME, and on KDE Plasma the app loads a small KWin script
while it runs. The Flatpak may not talk to KWin, so on KDE it recognizes only
terminals that show up in AT-SPI.

The status menu of the macOS menu bar and the Windows tray opens from a button in
GNOME's top bar, which the GNOME Shell extension adds. On other desktops, and on
GNOME while the extension is off, the app shows it from a tray icon
(StatusNotifierItem), as KDE Plasma, XFCE, Cinnamon and GNOME's AppIndicator
extension display it.

File Transcription transcribes audio and video files with the engine and model
of Dictation, in a plugin process of its own, so dictating goes on meanwhile.
Files come from the file dialog, by dropping them on the page, from Open With in
the file manager or as `typewhisper <files>`. GStreamer reads them, with the
codecs the distribution or the Flatpak runtime has. Transcripts export as plain
text, Markdown, SRT or WebVTT, with the timestamps of the engines that give them,
and can be saved automatically as each file is done.

As on macOS, a dictation can play a sound when the recording starts, when its
text is in and at an error: one of the app's own sounds, a sound of the desktop's
sound theme, or a file the user added. The start sound plays once the microphone
delivers. An added file is copied into the app's sounds folder, a hidden file
without its leading dots. A saved choice, which may come from another computer,
plays only a sound of that folder or a theme sound by its plain name; one that
names another place, such as `custom:../x.wav`, plays nothing.
While a dictation records, other apps can play more quietly and media players can
pause. Ducking lowers each other app's stream through PulseAudio, as on Windows,
and restores the exact volume afterwards, after a crash on the next start; a
volume the user changed during the recording is kept. Media
pause uses MPRIS, which the Flatpak reaches with `--talk-name=org.mpris.MediaPlayer2.*`.
The Flatpak sandbox does not see the desktop's sound themes, so it offers only the
app's own sounds and the user's files.

Each hotkey of the macOS app is its own global shortcut: hybrid, push-to-talk and
toggle, cancel, and copying or pasting the last transcription. The desktop assigns
the keys. Only hybrid suggests one, Ctrl+Alt+D; the Hotkeys page shows the keys and
opens the desktop's settings for them. Esc cancels a running dictation as on macOS:
on GNOME through the GNOME Shell extension, on other desktops through a second
portal session that holds Esc only while the dictation runs. Pausing the hotkeys
from the status menu frees their keys until they are resumed.

As on macOS and Windows, a local HTTP API and a command line tool let scripts
and other local tools transcribe files and control dictation with the model the
app has loaded. The API is off until Advanced turns it on. The packages install
the tool as `typewhisper` with completions for bash, zsh and fish; the Flatpak
runs it as `flatpak run com.typewhisper.TypeWhisper <command>`.
[docs/http-api.md](docs/http-api.md) describes both.

X11 sessions, such as Cinnamon, MATE and XFCE, have neither the RemoteDesktop nor
the GlobalShortcuts portal. There the app does without them: it puts the text on
the clipboard itself, presses the paste keys through the XTEST extension and
grabs its keys on the X server. Hybrid gets Ctrl+Alt+D and Esc cancels a running
dictation; the other hotkeys have no key, as the desktop has no settings for
them. Plasma on X11 has the GlobalShortcuts portal, so its hotkeys stay in
System Settings.

A key that another app holds stays with that app, and Home names it. XFCE and
MATE use Ctrl+Alt+D to show the desktop. Free it, then click Try Again on Home:

- XFCE: Settings › Window Manager › Keyboard, clear "Show desktop", or run
  `xfconf-query -c xfce4-keyboard-shortcuts -p '/xfwm4/custom/<Primary><Alt>d' -r`.
- MATE: Keyboard Shortcuts, disable "Hide all normal windows and set focus to the
  desktop", or run
  `gsettings set org.mate.Marco.global-keybindings show-desktop disabled`.

## Layout

| Path | Contents |
| --- | --- |
| `crates/typewhisper` | The GTK 4 and libadwaita app, the indicator overlay on KDE Plasma and other compositors with wlr-layer-shell, the tray icon, and the KWin script that reports the focused app |
| `crates/tw-platform` | Desktop services: microphone capture, sounds, audio ducking and media pause, global shortcuts, pasting through the portals, plugin secrets in the desktop's keyring |
| `crates/tw-formats` | Formats shared with the macOS, Windows and iOS apps, with conformance tests against fixtures written by the Mac app |
| `crates/tw-workflows` | Workflows in the macOS app's format, also with the website and hotkey triggers that Linux keeps but does not use yet; matching by app and Always as on macOS; the prompts workflows send to a language model |
| `crates/tw-plugin-protocol` | Wire protocol between the app and plugin processes |
| `crates/tw-plugin-host` | Finds installed plugins, starts them and calls them |
| `crates/tw-plugin-catalog` | Reads and checks the plugin catalog and picks how this installation gets each plugin; the format is in [docs/plugin-catalog.md](docs/plugin-catalog.md) |
| `crates/tw-openai-transcription` | Speech to text over OpenAI-style `/audio/transcriptions` endpoints, shared by the cloud plugins; the app takes Whisper's language names from it |
| `crates/tw-cloud-plugin` | The plugin process of the cloud transcription plugins: settings, recording, long recordings in parts, and the language models of those that also offer them |
| `crates/tw-cloud-llm` | The language models of the cloud plugins: requests to their services, model lists and the plugin process of a plugin that has only language models |
| `crates/tw-openai-compatible` | Server profiles of the OpenAI-compatible engine and the rules its requests follow, shared by the app and the plugin |
| `plugins/parakeet` | NVIDIA Parakeet and Parakeet Ultra through sherpa-onnx, as a plugin process |
| `plugins/whisper-cpp` | OpenAI Whisper through whisper.cpp, as a plugin process |
| `plugins/assemblyai` | AssemblyAI's speech to text, as a plugin process |
| `plugins/cerebras` | Cerebras' language models for workflows, as a plugin process |
| `plugins/claude` | Anthropic's Claude models for workflows, as a plugin process |
| `plugins/cohere` | Cohere Transcribe, as a plugin process |
| `plugins/deepgram` | Deepgram's Nova models, as a plugin process |
| `plugins/elevenlabs` | ElevenLabs' Scribe models, as a plugin process |
| `plugins/gemini` | Google's Gemini Transcribe and Gemini's language models, as a plugin process |
| `plugins/gladia` | Gladia's speech to text, as a plugin process |
| `plugins/groq` | Groq's hosted Whisper models and language models, as a plugin process |
| `plugins/mistral` | Mistral's Voxtral transcription models and chat models, as a plugin process |
| `plugins/openai` | OpenAI's transcription models, such as GPT Transcribe, and its language models, as a plugin process |
| `plugins/openrouter` | Speech to text and language models of OpenRouter's providers, such as Whisper and Chirp, as a plugin process |
| `plugins/openai-compatible` | Any server with OpenAI's API (LM Studio, Ollama, vLLM, OpenAI, Azure): transcription in batch or over the Realtime WebSocket, and language models |
| `plugins/speechmatics` | Speechmatics' batch speech to text, as a plugin process |
| `plugins/xai` | xAI's Grok speech to text and Grok language models, as a plugin process |
| `gnome-shell-extension` | Indicator overlay, status menu and focused-app reporting on GNOME |
| `packaging` | Flatpak manifests, `.deb` and `.rpm` packages, desktop file, AppStream metadata |
| `tools` | Headless VM sessions, probes for portal behaviour, Flatpak helpers |

## Translations

The app uses the system language. Besides English it speaks German, Spanish,
Japanese and Simplified Chinese, the languages of the macOS app. The texts are
gettext catalogs in `po/`, with the English text as the message ID. After adding
or changing a text in the code, run

```sh
tools/i18n/update-translations.py path/to/typewhisper-mac/TypeWhisper/Resources/Localizable.xcstrings
```

It adds the new texts to every catalog, takes the macOS app's translation where
the English text is the same, and lists the texts that still need one. CI fails
while a translation is missing. The desktop file and the AppStream metadata are
templates in `packaging/` (`*.in`); the script reads their texts with `xgettext`,
which needs the AppStream ITS rules that Linux distributions install with
AppStream. `tools/dev/install-dev.sh` and the Flatpak build compile the catalogs
and write the translated desktop file and metadata with `msgfmt`.

## Plugins

Every plugin is its own executable with a `manifest.json`. The app starts it and
talks to it over stdin and stdout (see `crates/tw-plugin-protocol`). A plugin
crash cannot take the app down. The Flatpak downloads plugins from the in-app
catalog on Discover Plugins into its data folder; they also come as Flatpak
extensions (`com.typewhisper.TypeWhisper.Plugin.*`) and as `.deb` and `.rpm`
packages that install into `/usr/lib/typewhisper/plugins`.
[docs/plugin-catalog.md](docs/plugin-catalog.md) describes the catalog, the
checks of a download, and the build without downloads for Flathub.

A plugin that needs settings, such as the API key of a cloud service, gets them
from the app over the same connection and stores nothing itself. The app keeps
the keys in the desktop's keyring: GNOME Keyring or KWallet through the Secret
Service, and inside Flatpak a keyring file that the Secret portal unlocks.

## Build

Fedora:

```sh
sudo dnf install gcc gcc-c++ cargo rust gettext cmake clang-devel gtk4-devel gtk4-layer-shell-devel libadwaita-devel pulseaudio-libs-devel gstreamer1-devel
cargo build --workspace
cargo test --workspace
cargo run -p typewhisper
```

Ubuntu 26.04: install `build-essential gettext cmake libclang-dev libgtk-4-dev libgtk4-layer-shell-dev libadwaita-1-dev libpulse-dev libgstreamer1.0-dev`
and Rust through rustup.

The Whisper plugin compiles whisper.cpp from source with CMake, and bindgen reads
its header with libclang. The build optimizes for the CPU it runs on.

To dictate with a development build, install it for your user first:

```sh
tools/dev/install-dev.sh
target/release/typewhisper
```

The script builds the release, installs a `.desktop` file that points at it and
copies the Parakeet, Whisper, AssemblyAI, Cerebras, Claude, Cohere, Deepgram,
ElevenLabs, Gemini, Gladia, Groq, Mistral, OpenAI, OpenAI-compatible, OpenRouter,
Speechmatics and xAI plugins to `~/.local/share/typewhisper/plugins`. The desktop portals refuse an app ID
without a matching `.desktop` file. In the window, set up the hotkeys, allow
typing (on GNOME, switch on "Allow Remote Interaction" in the dialog) and
download the speech model. Under Engine, pick Whisper and one of its models to
dictate with it instead of Parakeet, or a cloud service such as Groq or OpenAI
with your API key. For a
server with OpenAI's API, such as LM Studio, Ollama or vLLM, add a profile
under OpenAI Compatible, then pick OpenAI Compatible and the profile under
Engine. Workflows use the language models of Claude, Cerebras, Gemini, Groq,
Mistral, OpenAI, OpenRouter, xAI or an OpenAI Compatible profile once their
plugin has an API key.

Flatpak:

```sh
flatpak-builder --user --install --force-clean build-dir packaging/flatpak/com.typewhisper.TypeWhisper.json
flatpak-builder --user --install --force-clean build-dir packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Parakeet.json
flatpak run com.typewhisper.TypeWhisper
```

The app defines the extension point `com.typewhisper.TypeWhisper.Plugin`, and each
engine is an add-on of its own, mounted under `/app/plugins/<name>`. The app brings
none along, so install at least one. The second command builds Parakeet that way;
it needs the app installed first. The other add-ons build the same way from their
manifests in `packaging/flatpak/`:

| Add-on | Engine |
| --- | --- |
| `com.typewhisper.TypeWhisper.Plugin.Parakeet` | NVIDIA Parakeet, on this computer |
| `com.typewhisper.TypeWhisper.Plugin.Whisper` | Whisper through whisper.cpp, on this computer |
| `com.typewhisper.TypeWhisper.Plugin.AssemblyAI` | AssemblyAI's cloud |
| `com.typewhisper.TypeWhisper.Plugin.Cerebras` | Cerebras' cloud, for workflows only |
| `com.typewhisper.TypeWhisper.Plugin.Claude` | Anthropic's cloud, for workflows only |
| `com.typewhisper.TypeWhisper.Plugin.Cohere` | Cohere's cloud |
| `com.typewhisper.TypeWhisper.Plugin.Deepgram` | Deepgram's cloud |
| `com.typewhisper.TypeWhisper.Plugin.ElevenLabs` | ElevenLabs' cloud |
| `com.typewhisper.TypeWhisper.Plugin.Gemini` | Google's Gemini API |
| `com.typewhisper.TypeWhisper.Plugin.Gladia` | Gladia's cloud |
| `com.typewhisper.TypeWhisper.Plugin.Groq` | Groq's cloud |
| `com.typewhisper.TypeWhisper.Plugin.Mistral` | Mistral's cloud |
| `com.typewhisper.TypeWhisper.Plugin.OpenAI` | OpenAI's cloud |
| `com.typewhisper.TypeWhisper.Plugin.OpenAICompatible` | A server with OpenAI's API, such as LM Studio |
| `com.typewhisper.TypeWhisper.Plugin.OpenRouter` | The speech to text and language models on OpenRouter |
| `com.typewhisper.TypeWhisper.Plugin.Speechmatics` | Speechmatics' cloud |
| `com.typewhisper.TypeWhisper.Plugin.XAI` | xAI's cloud |

An add-on runs with the app's permissions, so the cloud engines use its network
access and keep their API keys in its keyring. A Flatpak build cannot tune
whisper.cpp for the CPU it later runs on, and without that whisper.cpp has no
vector instructions on x86_64. So the Whisper add-on carries two builds per architecture, one for any CPU
and one for x86-64-v3 or ARMv8.2 with dot products and half-precision arithmetic,
and its executable is a script that starts the one the CPU runs. The SDK has no
libclang, so it uses the bindings that the whisper-rs-sys crate ships.

The builds have no network access, as on Flathub. flatpak-builder downloads every
source beforehand and checks its hash. Cargo takes the crates from
`packaging/flatpak/cargo-sources.json`, so after every change to `Cargo.lock` run
`tools/flatpak/update-cargo-sources.sh` and commit the result; CI fails while the
file is out of date. The same goes for the license notices of the Rust crates in
`packaging/licenses/`, which the Flatpaks install: `tools/licenses/update-crate-licenses.sh`
writes them with cargo-about 0.9.3. The Parakeet add-on builds ONNX Runtime, sherpa-onnx and
their C++ libraries from source. github.com/microsoft/onnxruntime returns 404, so the ONNX
Runtime source comes from the matching release on
[TypeWhisper/onnxruntime](https://github.com/TypeWhisper/onnxruntime), a
`git archive` of the upstream release commit. Its CMake dependencies are sources
under `mirror/`, where ONNX Runtime looks for local copies before it downloads
anything; when ONNX Runtime changes version, take them from its `cmake/deps.txt`.
The build joins ONNX Runtime's static libraries into one `libonnxruntime.a`, the
library the sherpa-onnx crate links.

Packages for Debian, Ubuntu, Fedora and openSUSE:

```sh
packaging/native/build.sh
packaging/native/test.sh
```

The first builds the app and the plugins as `.deb` and `.rpm` in containers
with podman or docker, the second installs them in containers of Debian 13,
Ubuntu 26.04, Fedora 45 and openSUSE Leap 16.0 and checks them.
[docs/native-packages.md](docs/native-packages.md) describes the packages,
the distributions they are for, the package repositories at
packages.typewhisper.com and how a release gets there.

## Related

- [TypeWhisper for macOS](https://github.com/TypeWhisper/typewhisper-mac)
- [TypeWhisper for Windows](https://github.com/TypeWhisper/typewhisper-win)

## License

GPLv3, see [LICENSE](LICENSE). Commercial licensing: [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md).
Trademark policy: [TRADEMARK.md](TRADEMARK.md).
