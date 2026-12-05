# Tools

`vm/` starts complete desktop sessions without a display inside a VM, so portals,
settings daemons and dialogs behave as on a real desktop:

- `start-gnome-session-headless.sh`: GNOME Shell on a virtual monitor through `gnome-session`.
- `start-plasma-headless.sh`: KWin on a virtual output through Plasma's systemd units.

`desktop-probes/` are Python (PyGObject) scripts that exercise the portals TypeWhisper
uses and drive the session for tests:

| Script | Purpose |
| --- | --- |
| `global_shortcuts.py` | Bind a shortcut, log `Activated` and `Deactivated` |
| `insert_text.py` | Paste or type text through the RemoteDesktop and Clipboard portals |
| `target_app.py` | GTK 4 text view that logs what arrives |
| `layer_overlay.py` | Indicator as a layer-shell surface (KDE, wlroots) |
| `fake_app_shell_bridge.py` | App side of the GNOME Shell extension protocol |
| `plugin_host.py` | Install a plugin ZIP and run one transcription |
| `atspi_tool.py`, `atspi_press.py` | Read the accessibility tree, press dialog buttons |
| `mutter_keys.py`, `portal_keys.py` | Simulate keys on GNOME and through the portal |
| `screenshot.py` | Screenshot through the Screenshot portal |
| `feed_mic.py` | Play a WAV file into a virtual microphone in real time |
| `openai_server.py` | Small OpenAI-compatible server for testing the OpenAI-compatible plugin without a cloud account |
| `openai_plugin_check.py` | Drive the OpenAI-compatible plugin over the plugin protocol, print each answer as JSON |

`dev/install-dev.sh` installs a development build for the current user: a `.desktop`
file pointing at the build, which the portals need, the icon, the Parakeet, Whisper,
Groq and OpenAI-compatible plugins and the compiled translations.

`flatpak/update-cargo-sources.sh` writes `packaging/flatpak/cargo-sources.json` from
`Cargo.lock` with `flatpak-cargo-generator.py`, so the Flatpak builds get every crate
without network access. `--check` fails if the file does not match the lockfile.

`catalog/plugin_release.py` packs a plugin's Flatpak add-on as the ZIP of the plugin
catalog and writes its entry into `plugins-v1.json`; `catalog/test-plugin-zip.sh` starts a
ZIP in the bare GNOME runtime. The release workflow runs both, see
[docs/plugin-releases.md](../docs/plugin-releases.md).

`i18n/` keeps the translations in `po/` and builds what ships from them:

- `update-translations.py`: update the gettext catalogs in `po/` from the Rust sources; `--check` changes nothing and fails if a catalog is out of date or a translation is missing.
- `build-catalogs.sh`: compile the catalogs for every language in `po/LINGUAS` into a locale folder.
- `translate-packaging.sh`: write the desktop file and the AppStream metadata, with the translations, from their templates in `packaging/`.

`licenses/update-crate-licenses.sh` writes the license notices of the Rust crates that the
app and the plugins compile in to `packaging/licenses/`, with cargo-about. `--check`
changes nothing and fails while a file is out of date.

`ci/` holds the checks the workflows run:

- `check_pr_description.py`: check a pull request's title and description against the rules in `AGENTS.md`.
- `plugin_smoke.py`: start an installed plugin and check that it answers `initialize` and shuts down.

Results of the first run are in [docs/spike-2026-11.md](../docs/spike-2026-11.md).
