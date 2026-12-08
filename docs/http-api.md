# HTTP API and command line tool

The app serves the local HTTP API of the macOS and Windows apps, with the same
routes, answers and discovery file, so the command line tool, scripts and
other local tools work the same way on all three. It covers status, models,
file transcription, dictation control, the recorder, History, workflows and
the language models of Workflows. The dictionary's routes are not there yet.

## Turning it on

The API is off until **Enable API Server** under Advanced turns it on. It then
listens on `127.0.0.1:8978` (the setting `apiServerPort` changes the port; the
window has no field for it, as on macOS). **Require API Token** is on by
default: every route except `GET /v1/status` then needs the token, either as
`Authorization: Bearer <token>` or as `X-TypeWhisper-API-Token: <token>`.
Advanced shows whether the server runs, why it could not start, and copies the
token.

While the server runs, the app writes two files into its data folder,
`$XDG_DATA_HOME/typewhisper` (usually `~/.local/share/typewhisper`; in the
Flatpak `~/.var/app/com.typewhisper.TypeWhisper/data/typewhisper`), readable
only by the user:

- `api-discovery.json` with the fields of the Windows app: `version`, `port`,
  `token`, `host`, `base_url`, `pid`, `api_version` and
  `requires_authentication`.
- `api-port` with the port alone, for older clients.

Both go when the server stops or the app quits. The token stays the same
across restarts; it is kept in `$XDG_STATE_HOME/typewhisper/api-token`, not in
the desktop's keyring, because the server also starts at login without the
window, where a locked keyring would ask for a password.

## What the server accepts

- Connections to 127.0.0.1 only, and, as on Windows, only from processes of
  the user the app runs for: the server looks up the owner of the client's
  socket in `/proc/net/tcp`.
- The browser rules of the macOS app: the `Host` header must name the loopback
  address, an `Origin` must be a loopback page or not a web page, and a
  cross-site request (`Sec-Fetch-Site: cross-site`) needs the token or a
  loopback origin.
- Bodies with `Content-Length` up to 256 MiB (`Expect: 100-continue` is
  answered); chunked bodies get 411. At most four requests run at once.

Errors use the format of the other apps:
`{"error": {"code": "conflict", "message": "…"}}`, with the codes
`bad_request` (400), `unauthorized` (401), `forbidden` (403), `not_found`
(404), `method_not_allowed` (405), `conflict` (409), `payload_too_large` (413),
`service_unavailable` (503) and `error` for the rest. The routes for text use
the codes of the macOS app as well, listed under
[Workflows and language models](#workflows-and-language-models).

## Routes

| Route | Answer |
| --- | --- |
| `GET /v1/status` | `status` (`ready` or `no_model`), `engine`, `model`, `api_version`, and what this app supports, with `supports_workflow_dictation` and the `capabilities` `transcribe`, `llm` and `workflows` as on macOS |
| `GET /v1/models` | The models of the engine in use, in the format of the macOS app, with `selected`, and `downloaded` and `loaded` for local engines |
| `GET /v1/capabilities` | The routes, response formats, the upload limit and whether the token is required |
| `POST /v1/transcribe` | Transcribes uploaded audio: a multipart form with the audio in `file`, or the audio as the body with the options in `X-…` headers (macOS) or the query (Windows) |
| `POST /v1/transcribe/local-file` | Transcribes a file the app can read: `{"path": "/absolute/file.wav", …}` with the options as JSON fields |
| `POST /v1/dictation/start` | Starts a dictation as a hotkey does; its text is inserted. Returns the session `id`. `{"workflow_id": "…"}` runs that workflow on it |
| `POST /v1/dictation/stop` | Stops the recording, also one a hotkey started |
| `GET /v1/dictation/status` | `state` (`idle`, `recording`, `processing`), `is_recording`, `active_model`, and during a dictation `active_workflow` and `active_workflow_id` |
| `GET /v1/dictation/transcription?id=…` | The session's `status` (`recording`, `processing`, `completed`, `failed`) with its `transcription` or `error`; the last 32 sessions are kept |
| `POST /v1/recorder/start?mic=…&system_audio=…` | Starts a recording on Recorder, as its Start Recording button does. `mic` and `system_audio` (`true`, `false`, `1` or `0`) override the switches on Recorder for this recording. Returns the session `id` |
| `POST /v1/recorder/stop` | Stops the recording, also one started on Recorder. Returns the session `id` with `status` `finalizing`. While the recording starts, it answers 409, as on macOS |
| `GET /v1/recorder/status` | `recording`: whether a recording runs, also while it is paused, and from the moment it starts, as on macOS |
| `GET /v1/recorder/session?id=…` | The session's `status` (`recording`, `finalizing`, `completed`, `failed`), `output_file` and, when something went wrong, `error`; the last 32 sessions are kept |
| `GET /v1/history?q=…&limit=…&offset=…` | History's entries, newest first, in the format of the macOS app: `entries`, `total`, `limit` and `offset`. An entry has `id`, `text`, `raw_text`, `timestamp`, `app_name`, `app_bundle_id`, `app_url`, `duration`, `language`, `engine`, `model` and `words_count`, without those it has no value for. `limit` is 0 to 200 (default 50). `q` is one text, found whatever its case in the original and the final text, the app's name and the web page's domain |
| `DELETE /v1/history?id=…` | Deletes the entry with this ID and returns `{"deleted": true}`; 404 when no entry has the ID. Its recording is removed as well when possible: a recording that cannot be removed stays on disk and is only logged |
| `GET /v1/workflows` | The enabled workflows that process text: `id`, `name`, `template` |
| `POST /v1/workflows/run` | Runs a workflow on a text: `{"workflow_id": "…", "text": "…"}`, optionally with `language`. Returns `text`, `workflow_id`, `workflow_name` |
| `GET /v1/llm/models` | The language models of the enabled plugins that the managed settings offer: `provider_id`, `provider_name`, `model_id`, `name`, `ready` |
| `POST /v1/llm/process` | Runs a prompt: `{"system_prompt": "…", "text": "…"}`, optionally with `provider_id` and `model_id`. Returns `text` |
| `GET /v1/rules`, `GET /v1/profiles` | Every workflow under the names of earlier versions, in both `rules` and `profiles` |
| `PUT /v1/rules/toggle?id=…`, `PUT /v1/profiles/toggle?id=…` | Turns a workflow on or off and saves it, as its switch on Workflows does |
| `GET /v1/settings/export` | A settings backup in the format of the macOS app, as Export Settings on Advanced writes it with every category |
| `POST /v1/settings/import?mode=merge\|replace` | Imports a settings backup from the body, as Import Settings does with every category; `merge` (the default) only adds, `replace` also overwrites workflows with the same name. Returns the counts of the macOS app's `ImportResult` |

A transcription answers with `text`, `language`, `duration`,
`processing_time`, `engine` and `model`, or with the text alone for
`response_format=text`. It takes `language` or `language_hint` (repeatable),
`task` (`transcribe` or `translate`), `engine`, `model`, `response_format`,
`apply_corrections` and `normalize_numbers`. As on macOS, the engine gets the
dictionary terms, and the text gets numbers, dates and times written as in
every transcription (`normalize_numbers` overrides the setting on Dictation)
and then the dictionary corrections (`apply_corrections=false` leaves them
out). Snippets and the other steps of a dictation do not apply. With
`await_download` (usually `?await_download=1`,
as `typewhisper transcribe --await-download` sends it), it waits up to 20
minutes while the model is found, downloaded or loaded, and downloads a model
that is missing, as the model row's button does.

Where this app differs from the others:

- It transcribes with the engine and model chosen on Dictation, and with the
  engine's one dictation at a time. Another installed engine or model gets
  409, an unknown one 400. While a dictation runs, a transcription gets 409;
  while a transcription runs, a hotkey says "Still transcribing for another
  app."
- `response_format` is `json` or `text`; `verbose_json`, `srt` and `vtt` get
  400. `target_language` gets 501 and `detect_speakers` 503. `prompt` is
  accepted and has no effect yet.
- As on macOS, transcriptions are not saved to History; dictations started
  through the API are, as those of the hotkeys.
- History has no speaker routes (`/v1/history/speakers/…`), its entries have
  no `llm_usage` and `recording_id`, and `q` searches no sources or speaker
  names, as this app keeps none yet. As on macOS, both History routes work
  while "Save history" is off. When History cannot be saved, `DELETE` gets
  500, as on Windows.
- A recorder session has no `text`: the recording goes to File Transcription
  when "Send to File Transcription" is on, and the session is `completed` once
  its file is saved. `error` is left out unless something went wrong; a
  `completed` session can have one too, when the recording stopped by itself
  or its file had a problem but was saved. `output_file` follows a rename on
  Recorder and is left out for a `failed` session, once the recording went
  to the Trash, and once its file is no longer at that path, as after a move
  in a file manager. `GET /v1/recorder/recordings` is missing.
- GStreamer reads the audio, as on File Transcription: every audio and video
  format its installed plugins read, whatever the file's extension. macOS
  refuses a local file whose extension it does not list. Audio that cannot be
  read gets 500 "Transcription failed: …", as on macOS.

## Workflows and language models

`POST /v1/dictation/start` takes `workflow_id` as on macOS and Windows. An ID
that is not a UUID gets 400, a workflow that does not exist 404 and one that is
turned off 409 (`Workflow is disabled`). Otherwise that workflow runs on the
dictation's text whatever its trigger, also a Manual one, and the answer adds
`workflow_id` and `workflow_name`. Turned off or removed before the text is
ready, the dictation gets the workflow it would get without the ID, as on
macOS. `/v1/dictation/status` names the workflow of the dictation that runs.

A dictation's `transcription` has `text`, the text that was inserted, and
`raw_text`, the engine's text with numbers, dates and times written as in
every transcription, as macOS keeps it raw. The workflow, its language model,
spoken punctuation, snippets and dictionary corrections are in `text` only.

`/v1/workflows/run` and `/v1/llm/process` send text to a language model as a
dictation's workflow does, with the language models of the plugins and the
default model set on Workflows. They follow the limits of the macOS app:

- Bodies up to 512 KiB, `text` up to 400 KiB and `system_prompt` up to 32 KiB
  (413 `payload_too_large`); an empty `text` gets 400.
- One request at a time (429 `busy`) and 30 a minute (429 `rate_limited`).
- An answer within two minutes, else 504 `timeout`; a result larger than
  1 MiB gets 502 `llm_failed`.
- A workflow that does not exist gets 404 `workflow_not_found`, one that is
  turned off 409 `workflow_disabled`, and one without a prompt, such as a
  plain dictation workflow, 409 `workflow_not_runnable`.
- Without a language model that can take the request, the answer is 503
  `llm_not_configured`; a failing language model gives 502 `llm_failed`.
  Unlike on macOS, both name the reason.

The routes for text read no dictation and insert nothing, and their results
do not go to History. Linux translates with the language model also where
macOS would use Apple Translate, so such a workflow runs here too.

`/v1/rules` and `/v1/profiles` give each workflow with `id`, `name`,
`is_enabled`, `priority`, `bundle_identifiers`, `url_patterns`,
`input_language`, `language_mode` (`inherit`, `auto`, `exact` or `multiple`),
`language_hints` and `translation_target_language`. A toggle without a valid
`id` gets 400, one for a workflow that does not exist 404. No managed setting
locks the workflows, on macOS either.

## Managed settings

No managed setting turns the API on or off, as on macOS and Windows. The API
follows the same managed settings as the app (see
[managed-settings.md](managed-settings.md)): a transcription whose engine or
model they refuse, such as a cloud engine under `AllowCloudTranscription`,
gets 403 with the reason, before the audio is read and again right before it
goes to the engine, as for a dictation. So does any transcription while they
refuse every installed engine. A request that names a refused engine
or model gets 403 as well, and `await_download` does not download a model
under `AllowModelDownloads: false`. `/v1/dictation/start` gets 403 before the
recording starts, as on Windows (macOS answers 409); the dictation checks
again before its audio goes to the engine, as one of the hotkeys does. While
the engine starts, and after it restarts, it has no model yet. The checks
before the audio is read then leave the model out, so a transcription waits
for the enforced model with `await_download` or gets 503 while it loads, and
a dictation start gets 409.

`/v1/workflows/run` and `/v1/llm/process` get 403 `forbidden` with the
reason, as on macOS, when the managed settings refuse the language model the
request would use: a cloud provider under `AllowCloudTextProcessing: false`,
a plugin left out of `AllowedPlugins` or a provider left out of
`AllowedLlmProviders`. An enforced language model (`LlmProviderId` and
`LlmModelId`) takes the place of the workflow's language model, of the
default one and of `provider_id` and `model_id`, as on macOS, and the
request does not fall back to another. When it cannot be used, every
request gets 403 with the reason: its plugin is not installed or turned off,
the pair names a plugin with several providers but none of them, the
provider does not offer the model, or other keys refuse it. A request whose
text went out to a language model that is no longer the enforced one gets
403 as well. A dictation's workflow, also one that `workflow_id` chose, is
checked as for one of the hotkeys: the dictation keeps its text without the
workflow, and the Error Log notes the reason.

`/v1/llm/models` lists only what the managed settings offer, as Workflows
does: no refused plugin or provider, and under an enforced language model
only its provider with its model, or nothing while it cannot be used. macOS
lists the other allowed providers too, though the enforced one takes their
place.

## Settings backups

A backup is the JSON file of the macOS app's Export Settings, with
`schemaVersion` 1, so a Mac's backup imports here and this app's backup
imports on a Mac. The body of an import is the file as it is; one that misses
a field the Mac requires gets 400 "Request body is not a valid TypeWhisper
settings backup", and one larger than 256 MiB gets 413. Workflows, the
dictionary, snippets and History take effect at once. Preferences take effect
after the app restarts, and the API does not restart it. Profiles, prompt
actions and hotkeys are counted as skipped, since this app has none it could
set; missing plugins are skipped, not installed. While the app makes or
imports a backup on Advanced, or deletes its data, an import gets 409.

## Diagnostics

The support report on Advanced includes the API under `api`: whether it is
on and runs, its port and whether it asks for the token, but not the token.
As on Windows, the diagnostic log notes `api.configure.failed` when the
server cannot start. As on macOS, failed requests go to the client and not to
the Error Log, while a dictation started through the API is logged as one of
the hotkeys.

## Command line tool

The app's binary is also the command line tool: given a command, it runs the
command against the running app instead of starting the app. The `.deb` and
`.rpm` install it as `/usr/bin/typewhisper`, with completions for bash, zsh
and fish. The app's own options, such as `--page` and `--setup`, start with
dashes, and files given to the app, as Open With does, open File
Transcription: a first word that is a command runs it, and another word that
names an existing file, has a `/` or is not UTF-8 goes to the app. A file named like a
command needs a path, such as `./status`. `typewhisper --help` lists the commands and the
app's options.

The app's options are those of the Windows app: `--page <name>` with the
Windows page names, `--settings`, `--dashboard`, `--statistics`,
`--dictionary`, `--snippets`, `--sync-backup` (Advanced, where Backup &
Restore is), `--account` (About),
`--setup` (the setup wizard), `--files`, `--transcribe-file <file>` and
`--history`, which opens the History window, or the entry whose ID follows
it. A start while the app runs opens the page or window there and ends.

```
typewhisper status
typewhisper models
typewhisper transcribe recording.wav --language de --json
typewhisper transcribe - < recording.wav
typewhisper dictation start
typewhisper dictation start --workflow <id>
typewhisper dictation stop
typewhisper dictation result <id>
typewhisper history
typewhisper history search "meeting notes" --limit 10
typewhisper history --query invoice --offset 50
typewhisper last
typewhisper export typewhisper-settings.json
typewhisper import typewhisper-settings.json --replace
typewhisper completions bash
```

`--port` and `--api-token` (or `TYPEWHISPER_API_TOKEN`) override what the
discovery file says, and `--json` prints the answer as JSON. As the Windows
tool, `history` prints an entry a line, its time in UTC and its text, and
`last` only the text of the latest entry. The exit status is
1 for wrong arguments or a missing file, 2 when the app cannot be reached, and
3 when it answers with an error, as on macOS and Windows. A file given by its
path goes to `/v1/transcribe/local-file`, so the app reads it; audio on stdin
is uploaded. `export` and `import` take `-` for stdout and stdin.

In the Flatpak, the tool runs as
`flatpak run com.typewhisper.TypeWhisper <command>`, and Advanced shows an
alias for a shorter command. The sandbox cannot read the user's files, and the
app would need `--filesystem` access to change that, so audio comes on stdin
there, and backups go through stdout and stdin:

```
flatpak run com.typewhisper.TypeWhisper transcribe - < recording.wav
flatpak run com.typewhisper.TypeWhisper export - > typewhisper-settings.json
flatpak run com.typewhisper.TypeWhisper import - < typewhisper-settings.json
```
