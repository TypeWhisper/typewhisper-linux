# Managed settings

Administrators can fix TypeWhisper's settings for everyone on a computer.
The keys are the same as in the macOS app's configuration profiles and the
Windows app's Group Policy, so one set of values works on all three.
Advanced › Managed Settings in the app lists what it read and any problems.
Export Diagnostics on Advanced adds the same to the support report, with
`ManagedLicenseKey` only as set and texts other than IDs left out. A key set
twice inside a value is listed only in the app.

## The policy file

TypeWhisper reads `/etc/typewhisper/policy.json`. The file and its folder
must belong to root and be writable only by root:

```sh
sudo install -d -m 755 /etc/typewhisper
sudo install -m 644 policy.json /etc/typewhisper/policy.json
```

A file that the user running TypeWhisper could change is ignored, and the
app reports it. That is the case when the user owns the file or a folder on
its path, even without write access, as an owner can change the rights, or
may write to one of them. It is also the case when the file or a folder lies
on FUSE, which users can mount. A folder with the sticky bit, such as
`/tmp`, only counts when the user owns it. Links are followed one at a time,
and every folder the path passes counts. Every link on the path must belong
to root; otherwise the file counts as unreadable, and everything the keys
control waits until it is fixed. A link whose file is missing counts as
unreadable too: to remove the policy, remove the link.

The native app checks the file as the user who runs it. A user who may
create user namespaces can run TypeWhisper in a sandbox of their own, with
another file in place of the policy or none, for example with `bwrap` or
`unshare -Ur`, where they are root. The checks keep users from changing the
managed settings of TypeWhisper as it is installed; they do not stop a user
who builds such a sandbox. To close that, turn off user namespaces for users,
for example with the sysctl `user.max_user_namespaces=0`. That also affects
Flatpak and other software that uses them.

### Flatpak

The Flatpak sandbox does not see the host's `/etc`, and Flatpak does not
allow a narrower path below it. Give every user's TypeWhisper read access to
the host's `/etc` once:

```sh
sudo flatpak override --system --filesystem=host-etc:ro com.typewhisper.TypeWhisper
```

The app then reads the same file as `/run/host/etc/typewhisper/policy.json`.
Only `/etc` and the folders below it count there, as the sandbox's own
folders above it belong to the user. A link on the path must lead to a place
inside `/etc` with a relative target: the sandbox cannot follow a link to
another place on the host, so such a file counts as unreadable. The sandbox
shows the host's groups other than the user's own as `nobody`, and access
control lists only as the group's right to write. A file or folder there
that a group may write therefore counts as one the user could change.

A user can undo this for their own account with
`flatpak override --user --nofilesystem=host-etc com.typewhisper.TypeWhisper`,
and the Flatpak then runs without the managed settings. In the Flatpak they
are defaults that users keep unless they work around them. To enforce them,
install the native package, deb or rpm, and do not let users install the
Flatpak.

## Format

The file holds one JSON object. Keys at the top are enforced: the user
cannot change them. Keys in the `Recommended` object are defaults that the
user can change.

```json
{
  "TranscriptionProviderId": "com.typewhisper.parakeet",
  "TranscriptionModelId": "parakeet-tdt-0.6b-v3",
  "AllowCloudTranscription": false,
  "AllowPluginDownloads": false,
  "Recommended": {
    "LaunchAtLogin": true
  }
}
```

- Keys are case-sensitive. Keys TypeWhisper does not know are reported and
  have no effect.
- Booleans are `true` or `false`. Texts have at most 1024 characters and no
  control characters. Lists have at most 256 entries; an empty list allows
  nothing.
- `TranscriptionProviderId` and `TranscriptionModelId` only work together,
  both enforced or both recommended, and so do `LlmProviderId` and
  `LlmModelId`.
- An invalid enforced value blocks what its key controls until it is fixed.
  An invalid recommendation is reported and ignored. A file that is not a
  JSON object blocks everything the keys control.
- A key set twice keeps its last value, as in JSON, and is reported. A UTF-8
  byte order mark at the start of the file is skipped.
- A file larger than 1 MiB counts as unreadable.

TypeWhisper reads the file at the start, when it changes, every 30 seconds,
when its window becomes active, and on Refresh in Advanced › Managed
Settings.

## Keys on Linux

| Key | Type | Effect |
| --- | --- | --- |
| `TranscriptionProviderId`, `TranscriptionModelId` | text | The engine and model of every dictation; the pickers are locked. As a recommendation, the engine and model of a user who has not chosen one. |
| `AllowedTranscriptionProviders` | list | The engines that may transcribe. |
| `LlmProviderId`, `LlmModelId` | text | The language model of every workflow, also in Try It Out, in place of the workflow's own and the default one, without falling back to another. The language model pickers on Workflows and in the workflow editor are locked and keep the user's choices for when the key is gone. A language model that cannot be used, for example because its plugin is turned off, is the reason a workflow inserts the dictation without the language model, and Workflows and Managed Settings say why. As a recommendation, the default language model of a user who has not chosen one, once its provider is set up. |
| `AllowedLlmProviders` | list | The language models that workflows may send text to. Workflows do not offer the others, and a workflow that uses one inserts the dictation without the language model and says why. |
| `AllowedPlugins` | list | The plugins that may run and be installed. |
| `AllowCloudTranscription` | boolean | `false`: only engines that run on the computer transcribe. |
| `AllowCloudTextProcessing` | boolean | `false`: no text goes to a language model that does not run on the computer. Workflows do not offer such language models, and a workflow that uses one inserts the dictation without the language model and says so. The macOS app inserts the raw transcription then; Linux keeps the other steps, such as numbers, snippets and dictionary corrections. A cloud plugin that only processes text does not run and is not offered. |
| `AllowPluginDownloads` | boolean | `false`: Discover Plugins installs nothing, and plugins update only with the system or the software center. |
| `AllowModelDownloads` | boolean | `false`: models that are not downloaded yet cannot be downloaded. |
| `LaunchAtLogin` | boolean | Enforced: set and locked; once the key is gone, the user's setting from before comes back. In the Flatpak, the desktop may refuse that, and TypeWhisper does not ask again. Recommended: set once, at the start or when the file changes, for a user who has neither chosen nor completed the setup wizard, as on macOS. |
| `SkipOnboardingWhenReady` | boolean | Enforced `true`: the setup wizard does not open by itself while TypeWhisper can dictate, that is the portals are there, the desktop lets it paste, a hotkey has a key and the model is ready. At the start TypeWhisper waits up to 20 seconds for that, and opens the settings instead of the wizard. Nothing is saved as done, so the wizard opens at a later start when something is missing then, or once the key is gone. When something is missing, a wizard the user has not begun opens at the first step that is missing. Not recommendable, as on macOS and Windows. |
| `SuppressOptionalPrompts` | boolean | `true`, enforced or recommended: the hint on commercial license terms on Home does not show. An enforced value that is invalid hides it as well, as on Windows. The other prompts this key hides on macOS, such as the offer of the iOS app and What's New, do not exist on Linux. |

Engines and plugins are named by plugin ID: `com.typewhisper.parakeet`,
`com.typewhisper.whisper-cpp`, `com.typewhisper.groq` and
`com.typewhisper.openai-compatible`, or the ID of a plugin from the catalog.
An entry of the form `<plugin ID>:<provider ID>`, which names one provider of
a plugin on macOS, allows nothing on Linux.

Language models are named as on macOS. A plugin ID names each language model
of the plugin: `com.typewhisper.claude`, `com.typewhisper.groq`,
`com.typewhisper.cerebras` or `com.typewhisper.openai-compatible`. One
language model of a plugin is `<plugin ID>:<provider ID>`, such as
`com.typewhisper.openai-compatible:<profile ID>` for one server profile; the
provider IDs of Claude, Groq and Cerebras are `Claude`, `Groq` and
`Cerebras`. A provider ID alone, such as `Claude`, names nothing. In
`LlmProviderId`, the provider may also be named by its name, such as a
server profile's, and a plugin ID alone works only for a plugin with one
language model, so OpenAI Compatible needs the profile. The model is named
by the ID its provider lists, in any letter case; a server profile that lists
no models takes the model as named.

A model is named by the ID its engine gives it, in any letter case.
Parakeet's models are `parakeet-tdt-0.6b-v3-int8` and `parakeet-ultra-int8` on
Linux; the macOS IDs `parakeet-tdt-0.6b-v3` and `parakeet-ultra` name them too. For OpenAI Compatible, the model is the
ID of a server profile.

The restrictions apply where audio leaves for the engine and where text
leaves for a language model: a dictation or a batch on File Transcription
that runs when a key changes sends nothing more to an engine the key
refuses, or to another model than the enforced one, and a workflow sends
nothing more to a language model the key refuses, or to another one than
the enforced one.

A recommended engine and model apply once, for a user who has not chosen an
engine, as soon as the model is downloaded. They are saved as the user's
choice once the engine is set up, for example with its API key, and has
loaded the model. A model the user picks counts as a choice of its engine.

`AllowedPlugins`, `AllowCloudTranscription` and `AllowCloudTextProcessing`
judge a plugin by its manifest: its ID, whether it runs on the computer
(`locality`) and what it does. Only a plugin whose manifest says `local`
counts as running on the computer, as on macOS; OpenAI Compatible says
`configurable`, so its server profiles count as cloud services also when
they point at a server on the computer. TypeWhisper also loads plugins
from folders the user can write to, the user's data folder
(`~/.local/share/typewhisper/plugins`) and the folders in
`TYPEWHISPER_PLUGIN_PATH`. A user can put a plugin there whose manifest
claims another ID or says that it runs locally. The keys keep users from
using the plugins TypeWhisper offers against the policy; they do not stop a
user who writes or changes a plugin.

A recommended language model applies once, for a user who has not chosen a
default language model: Workflows shows Automatic, which the user did not
pick, or the settings come from a Mac with its own default, Apple
Intelligence. It is saved as the default language model once its provider
is set up, for example with its API key, and the user can change it then.

`AllowAPIKeySync` is accepted, and Managed Settings says that it has no
effect yet, as TypeWhisper for Linux does not have the feature it controls.

These keys do not apply on Linux and are ignored: `UpdateMode`,
`UpdateChannel` and `AllowedUpdateChannels` (updates come from the package
manager or Flatpak), `AllowHistoryAsk` and `ManagedLicenseKey`.
