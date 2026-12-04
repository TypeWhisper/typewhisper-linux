# HTTP API and command line tool

The app serves the local HTTP API of the macOS and Windows apps, with the same
routes, answers and discovery file, so the command line tool, scripts and
other local tools work the same way on all three. This first version covers
status, models, file transcription and dictation control. History,
dictionary, profiles, workflows and the recorder follow with those features.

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
`service_unavailable` (503) and `error` for the rest.

## Routes

| Route | Answer |
| --- | --- |
| `GET /v1/status` | `status` (`ready` or `no_model`), `engine`, `model`, `api_version`, and what this app supports |
| `GET /v1/models` | The models of the engine in use, in the format of the macOS app, with `selected`, and `downloaded` and `loaded` for local engines |
| `GET /v1/capabilities` | The routes, response formats, the upload limit and whether the token is required |
| `POST /v1/transcribe` | Transcribes uploaded audio: a multipart form with the audio in `file`, or the audio as the body with the options in `X-…` headers (macOS) or the query (Windows) |
| `POST /v1/transcribe/local-file` | Transcribes a file the app can read: `{"path": "/absolute/file.wav", …}` with the options as JSON fields |
| `POST /v1/dictation/start` | Starts a dictation as a hotkey does; its text is inserted. Returns the session `id` |
| `POST /v1/dictation/stop` | Stops the recording, also one a hotkey started |
| `GET /v1/dictation/status` | `state` (`idle`, `recording`, `processing`), `is_recording`, `active_model` |
| `GET /v1/dictation/transcription?id=…` | The session's `status` (`recording`, `processing`, `completed`, `failed`) with its `transcription` or `error`; the last 32 sessions are kept |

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
- GStreamer reads the audio, as on File Transcription: every audio and video
  format its installed plugins read, whatever the file's extension. macOS
  refuses a local file whose extension it does not list. Audio that cannot be
  read gets 500 "Transcription failed: …", as on macOS.
- `workflow_id` on `/v1/dictation/start` gets 404, as no workflows exist yet.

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
`--dictionary`, `--snippets`, `--sync-backup`, `--account` (About),
`--setup` (the setup wizard), `--files`, `--transcribe-file <file>` and
`--history`, which opens the History window, or the entry whose ID follows
it. A start while the app runs opens the page or window there and ends.

```
typewhisper status
typewhisper models
typewhisper transcribe recording.wav --language de --json
typewhisper transcribe - < recording.wav
typewhisper dictation start
typewhisper dictation stop
typewhisper dictation result <id>
typewhisper completions bash
```

`--port` and `--api-token` (or `TYPEWHISPER_API_TOKEN`) override what the
discovery file says, and `--json` prints the answer as JSON. The exit status is
1 for wrong arguments or a missing file, 2 when the app cannot be reached, and
3 when it answers with an error, as on macOS and Windows. A file given by its
path goes to `/v1/transcribe/local-file`, so the app reads it; audio on stdin
is uploaded.

In the Flatpak, the tool runs as
`flatpak run com.typewhisper.TypeWhisper <command>`, and Advanced shows an
alias for a shorter command. The sandbox cannot read the user's files, and the
app would need `--filesystem` access to change that, so audio comes on stdin
there:

```
flatpak run com.typewhisper.TypeWhisper transcribe - < recording.wav
```
