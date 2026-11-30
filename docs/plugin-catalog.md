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
and SHA-256 of the feed before the app unpacks it. The checksum ties the
download to the feed; it does not prove who published the feed, which is not
signed yet.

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

For now the app installs nothing itself. Every Flatpak takes the add-on
route until plugin downloads arrive: "Install…" opens
`appstream://<add-on ID>` through the OpenURI portal, so GNOME Software shows
the add-on (on KDE Plasma, Discover shows TypeWhisper's page with its
add-ons), and "Copy Command" gives `flatpak install [--user] <add-on ID>`.
Flatpak mounts add-ons only when a sandbox starts, so the app asks a new
sandbox through the Flatpak portal (`org.freedesktop.portal.Flatpak.Spawn`)
which add-ons it has whenever the page opens or the window comes back, and a
new one turns its row into "Restart". Restart starts the app in a new
sandbox through the same portal and quits; neither needs a permission in
the manifest. Native installs show the package manager's command.

## Test fixture

`crates/tw-plugin-catalog/tests/fixtures/plugins-v1.json` has one entry for
every state of a row in "Discover Plugins". Its downloads do not exist, and
their sizes and checksums are made up. `tests/fixture.rs` pins the route of
every entry on every kind of installation.

| Entry | Shows |
| --- | --- |
| NVIDIA Parakeet, Groq, OpenAI Compatible | The plugins of this repository at the version of their manifests, installable everywhere |
| Whisper | Version 0.2.0, one newer than its manifest: an update |
| OpenAI, Claude, Gemini, Filler Words | Installable everywhere |
| Deepgram | Only a download in `flatpak`: downloads switched off in the Flathub build |
| File Memory | No `package`: not for native installs |
| Webhook | Packages without `aur`: not for Arch Linux |
| Supertonic | No `flatpak`: not for the Flatpak |
| Qwen3 ASR | `x64` only: not for ARM |
| NVIDIA Canary | `minHostVersion` 1.0.0: needs a newer app |
