# Plugin catalog

The app's "Discover Plugins" page lists the plugins from one JSON file,
`plugins-v1.json`, published at
`https://typewhisper.github.io/typewhisper-linux/plugins-v1.json`. The crate
`crates/tw-plugin-catalog` reads and checks it, tells what kind of
installation the app is, and picks how that installation gets each plugin.
Its tests are the reference for this document.

The feed belongs to Linux. The macOS and Windows apps have catalogs of their
own with other fields. Plugin IDs are shared, though: a Linux plugin takes
the ID of the macOS plugin it mirrors, or of the Windows plugin where macOS
has none, because settings (`plugin.<id>.<name>`) and backups use the ID.

## Example

```json
{
  "schemaVersion": 1,
  "plugins": [
    {
      "id": "com.typewhisper.whisper-cpp",
      "name": "Whisper",
      "version": "0.2.0",
      "minHostVersion": "0.1.0",
      "protocolVersion": 1,
      "author": "TypeWhisper",
      "description": "Local speech recognition with OpenAI Whisper through whisper.cpp, 99 languages.",
      "descriptions": {
        "de": "Lokale Spracherkennung mit OpenAI Whisper über whisper.cpp, 99 Sprachen."
      },
      "categories": ["transcription"],
      "locality": "local",
      "detailsURL": "https://www.typewhisper.com/addons/whisper/",
      "platforms": ["linux"],
      "supportedArchitectures": ["x64", "arm64"],
      "flatpak": {
        "extension": "com.typewhisper.TypeWhisper.Plugin.Whisper",
        "runtime": "org.gnome.Platform//51",
        "downloads": {
          "x64": {
            "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-whisper-cpp-v0.2.0/com.typewhisper.whisper-cpp-0.2.0-flatpak-gnome51-x64.zip",
            "sha256": "90e5ef22a0c17ac558752a134e30248dc72099e0b6c85147b9e4e9ef97b3200f",
            "size": 4231877
          },
          "arm64": {
            "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-whisper-cpp-v0.2.0/com.typewhisper.whisper-cpp-0.2.0-flatpak-gnome51-arm64.zip",
            "sha256": "c094982d4c5011ebf0a25eebad08588b19e9cea1b3dfa59e22d557153c4d72c2",
            "size": 3876120
          }
        }
      },
      "package": {
        "name": "typewhisper-plugin-whisper",
        "formats": ["deb", "rpm", "aur"]
      }
    }
  ]
}
```

## Top level

| Field | Type | Rules |
| --- | --- | --- |
| `schemaVersion` | number | Must be `1`. |
| `plugins` | list | One object per plugin. May be empty. |

## Plugin entry

Every field is required unless the table says otherwise.

| Field | Type | Rules |
| --- | --- | --- |
| `id` | string | Two or more groups of lowercase letters and digits, joined by single dots or hyphens, such as `com.typewhisper.groq`. The same ID as in the plugin's `manifest.json`. |
| `name` | string | Not blank. |
| `version` | version | The plugin version in the release. |
| `minHostVersion` | version | The oldest TypeWhisper that can run this release. |
| `protocolVersion` | number | The plugin protocol it speaks, 1 or higher. The app runs only plugins of its own protocol. |
| `author` | string | Not blank. |
| `source` | string | Optional. `official` (the default) or `community`. |
| `description` | string | Not blank. In English. |
| `descriptions` | object | Optional. Translations of `description` keyed by language tag, such as `de`, `pt-BR` or `zh-Hans`. No blank texts. |
| `categories` | list of names | Not empty. The macOS names: `transcription`, `llm`, `tts`, `post-processor`, `file-automation`, `action`, `memory`, `utility`. |
| `locality` | string | `local`, `cloud` or `configurable` (the user picks a local or a cloud server). |
| `iconURL` | string | Optional. An `https://` address. |
| `detailsURL` | string | Optional. An `https://` address, usually the plugin's page on typewhisper.com. |
| `platforms` | list of names | Must contain `linux`. |
| `supportedArchitectures` | list of names | Not empty. `x64` and `arm64`, as in the plugin manifests. |
| `flatpak` | object | Optional. How the plugin reaches the Flatpak. |
| `package` | object | Optional. The plugin's system package. |

An entry needs `flatpak`, `package` or both.

The app shows the description in the language gettext uses for its texts:
the app language's catalog name (`de`, `zh_CN`), else the system's
`LANGUAGE` list or locale (`de_AT:de`, `pt_BR.UTF-8`). For each language in
turn it tries the whole tag, then shorter ones, so `de_AT` finds `de`,
`pt_BR` finds `pt-BR` before `pt`, and `zh-Hans-CN` finds `zh-Hans`. Keys for
Chinese name the script, as on macOS, so Chinese without a script takes it
from the region: `zh_CN`, `zh_SG` and a bare `zh` find `zh-Hans`; `zh_TW`,
`zh_HK` and `zh_MO` find `zh-Hant`. A language without a text passes to the
next one in the list. English, `C` and `POSIX` stop the search; then, or when
the list runs out, the app shows `description`.

A version is one to four whole numbers separated by dots, without leading
zeros, signs or suffixes: `0.2.0`, `1.10`, `2`. Versions compare number by
number, and missing numbers count as zero, so `1.0` and `1.0.0` are equal and
`0.10.0` is newer than `0.9.0`.

A list of names holds each name once. A name is lowercase letters and digits
joined by single hyphens; in `supportedArchitectures` it is lowercase letters,
digits and `_`.

### `flatpak`

| Field | Type | Rules |
| --- | --- | --- |
| `extension` | string | Optional. The Flatpak add-on, `com.typewhisper.TypeWhisper.Plugin.<Name>`, where `<Name>` has letters, digits and `_` and does not start with a digit. |
| `runtime` | string | The runtime and branch the downloads were built against, such as `org.gnome.Platform//51`. Required when `downloads` is there. |
| `downloads` | object | Optional. The plugin folder as a ZIP, keyed by architecture. Every key must be in `supportedArchitectures`. |

The object needs `extension`, `downloads` or both. Each download is:

| Field | Type | Rules |
| --- | --- | --- |
| `url` | string | `https://github.com/TypeWhisper/typewhisper-linux/releases/download/<tag>/<file>`. Tag and file name hold letters, digits, `_`, `+`, `-` and dots, never two dots in a row, and do not start with a dot. |
| `sha256` | string | 64 lowercase hexadecimal characters, as `sha256sum` prints them. |
| `size` | number | The exact length of the file in bytes, from 1 byte to 1 GiB. |

The ZIP is the plugin folder of the add-on build from the GNOME SDK, with
`manifest.json` at its top and the add-on's license notices under `licenses/`.
A plugin built against one runtime branch runs on that branch and every newer
one of the same runtime, not on older ones. [plugin-releases.md](plugin-releases.md)
describes how a release builds the ZIPs and publishes the feed.

### `package`

| Field | Type | Rules |
| --- | --- | --- |
| `name` | string | `typewhisper-plugin-<name>` in lowercase, the same in every format. |
| `formats` | list of names | Not empty. `deb` and `rpm` for TypeWhisper's own APT and DNF repositories, `aur` for the Arch User Repository. |

The add-on and the package names carry fixed prefixes so that a changed feed
cannot send the user to an unrelated Flatpak or system package.

## What the app rejects

The whole feed is unusable when it

- is larger than 4 MiB,
- is not a JSON object, or has no `plugins` list,
- has a `schemaVersion` other than 1,
- has two entries with the same `id`, valid or not,
- has two valid entries with the same `package.name` or `flatpak.extension`.

Otherwise the app drops each entry that breaks a rule above and keeps the
rest, so one broken entry does not hide the others. It logs why. The workflow
that publishes the feed refuses to publish while any entry is rejected.

Fetching is the app's job, not the crate's: the feed and every download come
over HTTPS only, also after redirects. A download must have exactly the size
and SHA-256 of the feed before the app unpacks it, see "Downloads" below. The
checksum ties the download to the feed; it does not prove who published the
feed, which is not signed yet.

## Compatibility

- Fields the app does not know are ignored, at every level.
- Lists of names may contain names the app does not know, such as a new
  category or architecture; the app ignores them. So an old app keeps the
  entry when a new name appears.
- `locality` and `source` must be values the app knows.
- A change older apps cannot read gets a new file, `plugins-v2.json`; the
  old file stays for them.

## How the app installs a plugin

### Kind of installation

`Installation::detect` decides from three inputs, so it can be tested
without the system it describes:

| Input | Comes from |
| --- | --- |
| Flatpak or not, and its runtime | `/.flatpak-info`, which only exists in a Flatpak sandbox; `[Application] runtime=runtime/org.gnome.Platform/aarch64/51` |
| Distribution | `ID` and `ID_LIKE` of `/etc/os-release` (or `/usr/lib/os-release`) |
| Downloads allowed | The build: Cargo feature `plugin-downloads`, on by default, off for Flathub |

| Installation | When |
| --- | --- |
| Flatpak with downloads | `/.flatpak-info` exists and the build allows downloads |
| Flatpak with add-ons | `/.flatpak-info` exists and the build allows no downloads |
| APT | `debian` or `ubuntu` in `ID`, then in `ID_LIKE` |
| DNF | `fedora`, `rhel` or `centos` |
| zypper | `suse`, `opensuse`, `opensuse-*`, `sles` or `sled` |
| Arch Linux | `arch` |
| Other | none of these, or no os-release |

`ID` is checked first, then each name in `ID_LIKE` in order, so Linux Mint
(`ID_LIKE="ubuntu debian"`) counts as APT and Manjaro (`ID_LIKE=arch`) as Arch
Linux.

### Route

`Entry::route` checks in this order and stops at the first reason:

1. `minHostVersion` is newer than the app: needs a newer app, naming the
   version.
2. `protocolVersion` is newer than the app's: needs a newer app. Older than
   the app's: needs a newer plugin.
3. `supportedArchitectures` leaves out this computer: not for this
   architecture.
4. The installation decides:

| Installation | Route | Otherwise |
| --- | --- | --- |
| Flatpak with downloads | Download the ZIP for this architecture, if `runtime` is the app's runtime on the same or an older branch. Else the add-on, if there is one. | Not for this architecture when there are downloads but none for it. Needs a newer app when the download needs a newer branch of the app's runtime. Not for this package form in every other case. |
| Flatpak with add-ons | The add-on, through GNOME Software or Discover. | Downloads switched off when the entry only has downloads. Not for this package form without a `flatpak` part. |
| APT, DNF, zypper | The package through PackageKit if the format (`deb` for APT, `rpm` for DNF and zypper) is in `formats`. Without PackageKit the app shows the command, such as `sudo apt install typewhisper-plugin-whisper`. | Not for this package form. |
| Arch Linux | The command `paru -S typewhisper-plugin-whisper`, if `aur` is in `formats`. | Not for this package form. |
| Other | | No packages for this system. |

The route says nothing about plugins that are already installed. The app
leaves those out of "Discover Plugins" and offers an update when the feed has
a higher `version` than the installed manifest.

## In the app

"Discover Plugins" loads the feed when the page opens, again after five
minutes, and after one minute while the last try failed; Retry asks at once.
The app keeps a copy with the server's ETag in
`$XDG_CACHE_HOME/typewhisper/catalog/`, so an unchanged feed is not sent
again. While the server cannot be reached, the page shows the copy and says
from when it is; without a copy it shows the error. At startup the copy alone
counts the installed plugins' updates for the sidebar, so the app contacts no
server before the page opens. Brand icons from `iconURL` are cached next to
the feed.

`TYPEWHISPER_CATALOG_URL` replaces the feed's address for tests: another
`https://` address, or a file such as the fixture,
`file:///path/to/plugins-v1.json`. A file is read as it is, without a copy.

### Downloads

The default build of the Flatpak downloads plugins itself, as the macOS and
Windows apps do. "Install" on a row starts the download of the ZIP for this
computer's architecture; the row shows its progress and "Cancel". The
download comes over HTTPS only, also after redirects, from
`https://github.com/TypeWhisper/typewhisper-linux/releases/download/`, and
stops after 30 seconds without data. It lands in
`$XDG_CACHE_HOME/typewhisper/catalog/downloads/` and must have exactly the
size and SHA-256 of the feed.

The app then unpacks it, as Windows does, into a new folder in
`$XDG_DATA_HOME/typewhisper/plugin-staging/`:

- only plain files and folders, no links, devices or pipes;
- no absolute paths, no `..`, `.` or empty parts, no backslashes, only UTF-8
  names, each name once;
- at most 20,000 entries and 4 GiB unpacked, and no entry larger than its
  header says;
- mode 755 for files the ZIP marks as executable, 644 for every other file;
- `manifest.json` at the top, with the feed's `id` and `version`, the app's
  plugin protocol, this computer's architecture, a `minHostVersion` the app
  meets, and its `executable` inside the folder and executable.

The plugin waits there until the app looks for its plugins again, which it
does once no dictation runs and the engine is not loading or downloading a
model. Only then does the app rename the folder to
`$XDG_DATA_HOME/typewhisper/plugins/<id>` (in the Flatpak
`~/.var/app/com.typewhisper.TypeWhisper/data/typewhisper/plugins/<id>`), so the
plugin folder never holds half a plugin and no plugin changes under a
dictation. A new plugin is switched on (`plugin.<id>.enabled` is `true`), gets
its page and leaves Discover Plugins; the app needs no restart. Failures show
in the row: "The download was interrupted.", "The download did not match the
catalog." (size or SHA-256), "The plugin package is damaged." (unpacking or
manifest), with the details in the log.

A plugin from the catalog whose entry has a higher version shows "Update" on
its page. The update downloads and checks the same way and replaces the
plugin's folder at the next search; the plugin's process starts again from the
new files, the app keeps running, and the plugin's models, settings and keys
stay. Meanwhile the old version waits in
`$XDG_DATA_HOME/typewhisper/plugin-backup/<id>` and goes once the new one is in
place. If the app quits or crashes in between, the next search puts the old
version back, so the plugin is always there in one version or the other. A
folder `plugins/<id>` that holds another plugin's manifest is never replaced.
An add-on's update arrives with the software updates and a package's with the
system's; their pages say so. A copy in the user's plugin folder on an
installation that does not download, such as a Flathub build or a native
install, shows how to install the newer version as an add-on ("Open in
Software") or as a package ("Copy Command"); the higher version then takes
over.

"Uninstall…" on the page of a plugin from the catalog asks first. Its switch
"Also remove downloaded models, settings and API key" is off by default; off,
only the plugin's folder and `plugin.<id>.enabled` go. On, its folder in
`plugin-data`, every `plugin.<id>.<name>` setting and its secrets in the
keyring go too, whatever the plugin's `locality`, as an earlier version may
have kept a key. What cannot be removed, such as models on a read-only disk,
stays named in the log, and the toast offers "Retry". If the plugin is the
engine in use, the first other engine that is on takes over and is saved, as
when its plugin is switched off. Installing or updating another plugin keeps
the engine in use.

At most one operation runs per plugin: a download until the plugin is in
place, a removal or a retry of what one left until its secrets are gone.
Anything else for the same plugin is refused meanwhile with a toast; only
Cancel stops a download. So a removal cannot take a key or models saved for
a new installation, and Retry is refused once the plugin is being installed
again, as what is left then belongs to the new installation.

The pages of add-ons show how to remove them instead ("Open in Software"),
and so do the pages of packages where PackageKit is missing: the package
manager's command for a package the catalog names.

### Packages through PackageKit

A native install (APT, DNF, zypper) installs and removes the catalog's plugin
packages through PackageKit on the system bus, as GNOME Software does.
"Install" on a row finds the package, reads the package lists once more
from the servers if PackageKit does not know it yet (dnf keeps them for 48
hours otherwise), and installs it with `ONLY_TRUSTED`. The
desktop asks for the password through polkit, and the row says "Waiting for
authentication…" meanwhile; a dismissed dialog leaves "Retry". If PackageKit
asks about a repository key, the app trusts it only when its full
fingerprint is one of TypeWhisper's two keys in `REPOSITORY_KEYS`. Once the package is in place,
the next search finds the plugin in `/usr/lib/typewhisper/plugins`, and the
toast says it is installed. The row shows a spinner without a percentage, as
dnf5 starts its percentage again for every step.

"Uninstall…" on the page of a plugin from a package removes the package the
same way, with the same switch for models, settings and API key. PackageKit
first simulates the removal. If it would take other packages along, such as
the app when dnf installed it only for the plugin, nothing is removed and the
toast says to use the package manager. The app runs one package change at a
time, so its own changes cannot get between the simulation and the removal.
A package manager run in a terminal can, for example by removing another
plugin while the app waits for authentication, and PackageKit has no way to
hold a removal to what its simulation reported.

The page asks PackageKit for its repositories when it opens or the window
comes back. Without an enabled repository whose ID or description contains
"typewhisper", it offers "Set Up…" with the commands from
[native-packages.md](native-packages.md). Fedora's dnf5 backend keeps the
repositories it read when PackageKit started, so after the app starts and
after the commands were shown, a missing repository makes the app read the
package lists again once, without asking for a password. Without PackageKit,
or when its service does not start, the rows and pages show the package
manager's commands.

`cargo run -p tw-platform --example packagekit -- repos` prints the
repositories as PackageKit reports them; `resolve`, `refresh`, `install` and
`remove` take package names and talk to PackageKit the way the app does.

### Builds without downloads

The Cargo feature `plugin-downloads` of the `typewhisper` crate switches the
downloads on and is on by default. A build for Flathub leaves it out:

```sh
cargo build --release --locked --offline -p typewhisper --no-default-features
```

Such a Flatpak takes the add-on route for every plugin: "Install…" opens
`appstream://<add-on ID>` through the OpenURI portal, so GNOME Software shows
the add-on (on KDE Plasma, Discover shows TypeWhisper's page with its
add-ons), and "Copy Command" gives `flatpak install [--user] <add-on ID>`.
Flatpak mounts add-ons only when a sandbox starts, so the app asks a new
sandbox through the Flatpak portal (`org.freedesktop.portal.Flatpak.Spawn`)
which add-ons it has whenever the page opens or the window comes back, and a
new one turns its row into "Restart". Restart starts the app in a new
sandbox through the same portal and quits; neither needs a permission in the
manifest. The default build offers an add-on too, for a plugin without a
download for this computer.

Native installs never download, with or without the feature; they install
packages through PackageKit or show the package manager's command.

### Testing downloads

The feed and the ZIPs of a real release are not needed. A feed in a file,
given with `TYPEWHISPER_CATALOG_URL=file:///path/to/plugins-v1.json`, may name
downloads as `file://` addresses of files right next to it, such as
`file:///path/to/com.typewhisper.groq-0.1.1-flatpak-gnome51-arm64.zip`. Size,
SHA-256, unpacking and the manifest are checked as for a release. A feed from
an `https://` address only takes release downloads, so users never get a
download from anywhere else. `tools/catalog/plugin_release.py pack` makes the
ZIPs as the release workflow does.

## Test fixture

`crates/tw-plugin-catalog/tests/fixtures/plugins-v1.json` has one entry for
every state of a row in "Discover Plugins". Its downloads do not exist, and
their sizes and checksums are made up. `tests/fixture.rs` pins the route of
every entry on every kind of installation.

| Entry | Shows |
| --- | --- |
| NVIDIA Parakeet, AssemblyAI, Cerebras, Claude, Cohere, ElevenLabs, Gemini, Gladia, Groq, Mistral, OpenAI, OpenAI Compatible, OpenRouter, Speechmatics, xAI / Grok | The plugins of this repository at version 0.1.0, installable everywhere |
| Whisper | Version 0.2.0, one newer than the 0.1.0 that the tests install: an update |
| Filler Words | Installable everywhere |
| Deepgram | The plugin of this repository, but only a download in `flatpak`: downloads switched off in the Flathub build |
| File Memory | No `package`: not for native installs |
| Webhook | Packages without `aur`: not for Arch Linux |
| Supertonic | No `flatpak`: not for the Flatpak |
| Qwen3 ASR | `x64` only: not for ARM |
| NVIDIA Canary | `minHostVersion` 1.0.0: needs a newer app |
