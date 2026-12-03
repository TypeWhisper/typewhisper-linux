# Managed settings

Administrators can fix TypeWhisper's settings for everyone on a computer.
The keys are the same as in the macOS app's configuration profiles and the
Windows app's Group Policy, so one set of values works on all three.
Advanced › Managed Settings in the app lists what it read and any problems.

## The policy file

TypeWhisper reads `/etc/typewhisper/policy.json`. The file and its folder
must belong to root and be writable only by root:

```sh
sudo install -d -m 755 /etc/typewhisper
sudo install -m 644 policy.json /etc/typewhisper/policy.json
```

A file that the user running TypeWhisper may change is ignored, and the app
reports it.

### Flatpak

The Flatpak sandbox does not see the host's `/etc`, and Flatpak does not
allow a narrower path below it. Give every user's TypeWhisper read access to
the host's `/etc` once:

```sh
sudo flatpak override --system --filesystem=host-etc:ro com.typewhisper.TypeWhisper
```

The app then reads the same file as `/run/host/etc/typewhisper/policy.json`.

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
  both enforced or both recommended.
- An invalid value blocks what its key controls until it is fixed. A file
  that is not a JSON object blocks everything the keys control.

TypeWhisper reads the file at the start, when it changes, every 30 seconds,
when its window becomes active, and on Refresh in Advanced › Managed
Settings.

## Keys on Linux

| Key | Type | Effect |
| --- | --- | --- |
| `TranscriptionProviderId`, `TranscriptionModelId` | text | The engine and model of every dictation; the pickers are locked. As a recommendation, the engine and model of a user who has not chosen one. |
| `AllowedTranscriptionProviders` | list | The engines that may transcribe. |
| `AllowedPlugins` | list | The plugins that may run and be installed. |
| `AllowCloudTranscription` | boolean | `false`: only engines that run on the computer transcribe. |
| `AllowCloudTextProcessing` | boolean | `false`: a cloud plugin that only processes text does not run and is not offered. |
| `AllowPluginDownloads` | boolean | `false`: Discover Plugins installs nothing, and plugins update only with the system or the software center. |
| `AllowModelDownloads` | boolean | `false`: models that are not downloaded yet cannot be downloaded. |
| `LaunchAtLogin` | boolean | Enforced: set and locked; once the key is gone, the user's setting from before comes back. Recommended: set once for a user who has not chosen. |

Engines and plugins are named by plugin ID: `com.typewhisper.parakeet`,
`com.typewhisper.whisper-cpp`, `com.typewhisper.groq` and
`com.typewhisper.openai-compatible`, or the ID of a plugin from the catalog.
An entry of the form `<plugin ID>:<provider ID>`, which names one provider of
a plugin on macOS, allows nothing on Linux.

A model is named by the ID its engine gives it. Parakeet's model is
`parakeet-tdt-0.6b-v3-int8` on Linux; the macOS ID `parakeet-tdt-0.6b-v3`
names it too. For OpenAI Compatible, the model is the ID of a server profile.

These keys are accepted, and Managed Settings says that they have no effect
yet, as TypeWhisper for Linux does not have the features they control:
`LlmProviderId`, `LlmModelId`, `AllowedLlmProviders`,
`SkipOnboardingWhenReady`, `SuppressOptionalPrompts` and `AllowAPIKeySync`.

These keys do not apply on Linux and are ignored: `UpdateMode`,
`UpdateChannel` and `AllowedUpdateChannels` (updates come from the package
manager or Flatpak), `AllowHistoryAsk` and `ManagedLicenseKey`.
