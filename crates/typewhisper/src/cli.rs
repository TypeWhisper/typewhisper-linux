//! The command line tool of the macOS and Windows apps: `typewhisper status`,
//! `typewhisper transcribe audio.wav` and so on. It is the app's own binary,
//! which runs a command instead of the app when it is given one, and talks
//! to the running app through its local API, so the model stays loaded.
//!
//! Its texts are English, as on macOS and Windows, since scripts read them.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::api::discovery::{self, DEFAULT_PORT};
use crate::api::http::{MAX_BODY, percent_encode};
use crate::sandbox;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(10);
/// Long recordings take a while on a CPU.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// A settings backup with a long history, as on macOS.
const BACKUP_TIMEOUT: Duration = Duration::from_secs(300);
/// The command that runs the tool in the Flatpak.
const FLATPAK_COMMAND: &str = "flatpak run com.typewhisper.TypeWhisper";

/// The options that may come before a command, and those that ask for its
/// help.
const CLI_OPTIONS: [&str; 5] = ["--port", "--api-token", "--json", "--help", "-h"];
/// The commands, `help` and the one the completion scripts call.
const COMMANDS: [&str; 11] = [
    "transcribe",
    "status",
    "models",
    "dictation",
    "history",
    "last",
    "export",
    "import",
    "completions",
    "help",
    "__complete",
];
/// Commands of the macOS and Windows tools that need what this app does not
/// have yet.
const NOT_YET: [&str; 2] = ["audio", "profiles"];

/// Whether the arguments ask for the command line tool rather than the app.
/// The app's own options, such as `--background`, `--page` and `--version`,
/// start with dashes. The app also takes files to transcribe, as Open With
/// passes them: a first word that names a command is one, and so is a word
/// that names no file and has no `/`, so that a mistyped command gets the
/// tool's message. A file named like a command needs a path, such as
/// `./status`. A word that is not UTF-8 names a file, never a command.
pub fn wanted(args: &[OsString]) -> bool {
    wanted_with(args, Path::exists)
}

fn wanted_with(args: &[OsString], exists: impl Fn(&Path) -> bool) -> bool {
    let Some(first) = args.get(1) else {
        return false;
    };
    // The word as it is: a file's name need not be UTF-8.
    let bytes = first.as_encoded_bytes();
    if bytes.starts_with(b"-") {
        return CLI_OPTIONS.iter().any(|o| {
            bytes
                .strip_prefix(o.as_bytes())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"="))
        });
    }
    let Some(word) = first.to_str() else {
        return false;
    };
    COMMANDS.contains(&word)
        || NOT_YET.contains(&word)
        || !word.contains('/') && !exists(Path::new(first))
}

/// Runs the command in `args`, the program's name first, and returns the
/// exit status.
pub fn run(args: &[String]) -> i32 {
    let options = match Options::parse(&args[1..]) {
        Ok(Parsed::Help) => {
            print!("{}", usage());
            return 0;
        }
        Ok(Parsed::Run(options)) => *options,
        Err(message) => return fail(&Failure::Input(message)),
    };
    let code = match execute(&options) {
        Ok(output) => {
            if !output.is_empty() {
                println!("{output}");
            }
            0
        }
        Err(failure) => fail(&failure),
    };
    let _ = io::stdout().flush();
    code
}

fn fail(failure: &Failure) -> i32 {
    eprintln!("{}", failure.message());
    failure.code().into()
}

#[derive(Debug, PartialEq)]
enum Failure {
    /// Wrong arguments or a missing file.
    Input(String),
    Connection(u16),
    /// The app answered with an error.
    Server {
        status: u16,
        message: String,
    },
    /// The answer was not what the app sends.
    Invalid,
    /// A dictation ended without text.
    Dictation(String),
}

impl Failure {
    fn code(&self) -> u8 {
        match self {
            Failure::Input(_) => 1,
            Failure::Connection(_) => 2,
            Failure::Server { .. } | Failure::Invalid | Failure::Dictation(_) => 3,
        }
    }

    fn message(&self) -> String {
        match self {
            Failure::Input(message) => format!("Error: {message}"),
            Failure::Connection(port) => format!(
                "Error: Cannot connect to TypeWhisper on port {port}.\n\n\
                 Make sure TypeWhisper is running and the API server is enabled:\n  \
                 1. Open TypeWhisper\n  \
                 2. Go to Advanced\n  \
                 3. Turn on \"Enable API Server\""
            ),
            Failure::Server { status: 401, .. } => "Error: API authentication failed.\n\n\
                 Restart TypeWhisper so the CLI can refresh its local API token, or pass --api-token / TYPEWHISPER_API_TOKEN when using a custom port."
                .to_owned(),
            Failure::Server { status, message } => {
                format!("Error: Server returned {status} - {message}")
            }
            Failure::Invalid => "Error: Invalid response from server.".to_owned(),
            Failure::Dictation(message) => format!("Error: {message}"),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Options {
    command: String,
    positionals: Vec<String>,
    port: Option<u16>,
    token: Option<String>,
    json: bool,
    language: Option<String>,
    hints: Vec<String>,
    task: Option<String>,
    translate_to: Option<String>,
    engine: Option<String>,
    model: Option<String>,
    await_download: bool,
    no_corrections: bool,
    workflow: Option<String>,
    /// `import --replace`.
    replace: bool,
    /// `history --query`, `--limit` and `--offset`.
    query: Option<String>,
    limit: Option<u8>,
    offset: Option<u32>,
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Run(Box<Options>),
}

impl Options {
    fn parse(args: &[String]) -> Result<Parsed, String> {
        let mut options = Options::default();
        let mut command = None;
        let mut flags = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
                _ => (arg.as_str(), None),
            };
            let mut value = |name: &str| {
                inline
                    .clone()
                    .or_else(|| args.next().cloned())
                    .ok_or_else(|| format!("{name} requires a value."))
            };
            match name {
                "--help" | "-h" => return Ok(Parsed::Help),
                "help" if command.is_none() => return Ok(Parsed::Help),
                "--json" => options.json = true,
                "--await-download" => options.await_download = true,
                "--no-corrections" => options.no_corrections = true,
                "--replace" => options.replace = true,
                "--port" => {
                    let port = value(name)?;
                    options.port = Some(
                        port.parse()
                            .ok()
                            .filter(|p| *p > 0)
                            .ok_or("--port requires a number.")?,
                    );
                }
                "--api-token" => {
                    let token = value(name)?;
                    if token.is_empty() {
                        return Err("--api-token requires a value.".into());
                    }
                    options.token = Some(token);
                }
                "--language" => options.language = Some(value(name)?),
                "--language-hint" => options.hints.push(value(name)?),
                "--task" => options.task = Some(value(name)?),
                "--translate-to" => options.translate_to = Some(value(name)?),
                "--engine" => options.engine = Some(value(name)?),
                "--model" => options.model = Some(value(name)?),
                "--workflow" => options.workflow = Some(value(name)?),
                "--query" => options.query = Some(value(name)?),
                "--limit" => {
                    let limit = value(name).ok().and_then(|v| v.parse().ok());
                    options.limit = Some(
                        limit
                            .filter(|l| *l <= 200)
                            .ok_or("--limit requires a number between 0 and 200.")?,
                    );
                }
                "--offset" => {
                    let offset = value(name).ok().and_then(|v| v.parse::<i32>().ok());
                    options.offset = Some(
                        offset
                            .and_then(|o| u32::try_from(o).ok())
                            .ok_or("--offset requires a nonnegative integer.")?,
                    );
                }
                _ if arg.starts_with('-') && arg != "-" => {
                    return Err(format!("Unknown option '{arg}'."));
                }
                _ if command.is_none() => command = Some(arg.clone()),
                _ => options.positionals.push(arg.clone()),
            }
            if name.starts_with("--") {
                flags.push(name.to_owned());
            }
        }
        let Some(command) = command else {
            return Ok(Parsed::Help);
        };
        options.command = command;
        options.validate(&flags)?;
        Ok(Parsed::Run(Box::new(options)))
    }

    /// Checks the arguments against the command, as the Windows tool does.
    fn validate(&self, flags: &[String]) -> Result<(), String> {
        let p = &self.positionals;
        let action = p.first().map(String::as_str);
        let valid = match self.command.as_str() {
            "status" => p.is_empty(),
            "transcribe" => p.len() <= 1,
            "models" => p.is_empty() || p.len() == 1 && action == Some("list"),
            "dictation" => {
                p.len() == 1 && matches!(action, Some("start" | "stop" | "status"))
                    || p.len() == 2 && action == Some("result")
            }
            "history" => {
                p.is_empty()
                    || p.len() == 1 && action == Some("last")
                    || p.len() == 2 && action == Some("search")
            }
            "last" => p.is_empty(),
            "completions" => p.len() == 1,
            "__complete" => p.len() == 1,
            "export" if p.len() != 1 => {
                return Err("export requires exactly one output file.".into());
            }
            "import" if p.len() != 1 => {
                return Err("import requires exactly one input file.".into());
            }
            "export" | "import" => true,
            command if NOT_YET.contains(&command) => {
                return Err(format!(
                    "'{command}' is not available in TypeWhisper for Linux yet."
                ));
            }
            command => {
                return Err(format!(
                    "Unknown command '{command}'. Run typewhisper --help for usage."
                ));
            }
        };
        if !valid {
            return Err(format!(
                "Invalid command or arguments for '{}'. Run typewhisper --help for usage.",
                self.command
            ));
        }
        let mut allowed = vec!["--port", "--api-token", "--json"];
        match self.command.as_str() {
            "transcribe" => allowed.extend([
                "--language",
                "--language-hint",
                "--task",
                "--translate-to",
                "--engine",
                "--model",
                "--await-download",
                "--no-corrections",
            ]),
            "dictation" if action == Some("start") => allowed.push("--workflow"),
            "import" => allowed.push("--replace"),
            "history" if action != Some("last") => {
                allowed.extend(["--query", "--limit", "--offset"]);
            }
            "__complete" => allowed.push("--engine"),
            _ => {}
        }
        if let Some(flag) = flags.iter().find(|f| !allowed.contains(&f.as_str())) {
            return Err(format!("{flag} is not valid for this command."));
        }
        if self.language.is_some() && !self.hints.is_empty() {
            return Err("--language and --language-hint cannot be used together.".into());
        }
        if self
            .task
            .as_deref()
            .is_some_and(|t| t != "transcribe" && t != "translate")
        {
            return Err("--task must be transcribe or translate.".into());
        }
        if self.command == "history" && action == Some("search") && self.query.is_some() {
            return Err("Use either history search <query> or --query.".into());
        }
        if action == Some("result") && !discovery::is_uuid(&p[1]) {
            return Err("dictation result requires a session ID.".into());
        }
        Ok(())
    }
}

fn execute(options: &Options) -> Result<String, Failure> {
    match options.command.as_str() {
        "completions" => {
            return completions(&options.positionals[0])
                .map(str::to_owned)
                .ok_or_else(|| {
                    Failure::Input(
                        "Use 'completions bash', 'completions zsh' or 'completions fish'.".into(),
                    )
                });
        }
        // For the completion scripts: silent when the app cannot be reached.
        "__complete" => {
            let client = Client::discover(options);
            let ids = client
                .get("/v1/models", CONNECT_TIMEOUT)
                .map(|models| {
                    complete_ids(&models, &options.positionals[0], options.engine.as_deref())
                })
                .unwrap_or_default();
            return Ok(ids.join("\n"));
        }
        _ => {}
    }
    let client = Client::discover(options);
    let json = options.json;
    match options.command.as_str() {
        "status" => client
            .get("/v1/status", TIMEOUT)
            .map(|status| format_status(&status, json)),
        "models" => client
            .get("/v1/models", TIMEOUT)
            .map(|models| format_models(&models, json)),
        "transcribe" => {
            transcribe(&client, options).map(|result| format_transcription(&result, json))
        }
        "dictation" => dictation(&client, options),
        "history" | "last" => history(&client, options),
        "export" => export(&client, options),
        "import" => import(&client, options).map(|result| format_import(&result, json)),
        _ => unreachable!("validated"),
    }
}

/// Where the app listens, and its token.
struct Client {
    port: u16,
    token: Option<String>,
}

impl Client {
    /// The port and token from the options, the environment and the
    /// discovery file of the running app, in that order.
    fn discover(options: &Options) -> Self {
        let found = discovery::read().filter(|d| match d.pid {
            // A file the app left behind when it crashed names a process
            // that is gone. In the Flatpak, each run has its own processes.
            Some(pid) if !sandbox::in_flatpak() => Path::new(&format!("/proc/{pid}")).exists(),
            _ => true,
        });
        let port = options
            .port
            .or(found.as_ref().map(|d| d.port))
            .unwrap_or(DEFAULT_PORT);
        let environment = std::env::var("TYPEWHISPER_API_TOKEN")
            .ok()
            .filter(|t| !t.is_empty());
        let token = options
            .token
            .clone()
            .or(environment)
            .or(found.and_then(|d| d.token));
        Self { port, token }
    }

    fn get(&self, path: &str, timeout: Duration) -> Result<Value, Failure> {
        self.send("GET", path, None, timeout)
    }

    fn post_json(&self, path: &str, body: &Value, timeout: Duration) -> Result<Value, Failure> {
        let body = serde_json::to_vec(body).map_err(|_| Failure::Invalid)?;
        self.send(
            "POST",
            path,
            Some(("application/json", body.as_slice())),
            timeout,
        )
    }

    /// One request, over a connection of its own and without a proxy, so
    /// the token goes nowhere but to the app.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let body = self.send_for_bytes(method, path, body, timeout)?;
        serde_json::from_slice(&body).map_err(|_| Failure::Invalid)
    }

    /// [`Client::send`], for the body as the app sent it.
    fn send_for_bytes(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
    ) -> Result<Vec<u8>, Failure> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let connection = Failure::Connection(self.port);
        let mut stream =
            TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|_| connection)?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.port
        );
        if let Some(token) = &self.token {
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some((content_type, body)) = body {
            head.push_str(&format!(
                "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        head.push_str("\r\n");
        let sent = stream
            .write_all(head.as_bytes())
            .and_then(|()| body.map_or(Ok(()), |(_, body)| stream.write_all(body)));
        // The app may refuse a request before its body; its answer counts.
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer);
        if answer.is_empty() {
            sent.and(read).map_err(|_| Failure::Connection(self.port))?;
            return Err(Failure::Invalid);
        }
        let (status, body) = parse_response(&answer).ok_or(Failure::Invalid)?;
        if !(200..300).contains(&status) {
            let value = serde_json::from_slice::<Value>(body).ok();
            let message = value
                .as_ref()
                .and_then(|v| v["error"]["message"].as_str())
                .unwrap_or("Unknown error")
                .to_owned();
            return Err(Failure::Server { status, message });
        }
        Ok(body.to_vec())
    }
}

/// The status and the body of an HTTP/1.1 response.
fn parse_response(answer: &[u8]) -> Option<(u16, &[u8])> {
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&answer[..end]).ok()?;
    let status = head.split(' ').nth(1)?.parse().ok()?;
    let mut body = &answer[end + 4..];
    let length = head.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    });
    if let Some(length) = length {
        body = body.get(..length)?;
    }
    Some((status, body))
}

/// A file goes to the app by its path, as on macOS. Audio from stdin, and
/// any file in the Flatpak, whose sandbox the app does not share, goes as
/// an upload.
fn transcribe(client: &Client, options: &Options) -> Result<Value, Failure> {
    let file = options
        .positionals
        .first()
        .filter(|path| *path != "-")
        .map(PathBuf::from);
    let mut query = String::new();
    if options.await_download {
        query.push_str("?await_download=1");
    }
    let flatpak = sandbox::in_flatpak();
    if let Some(file) = &file
        && !file.is_file()
    {
        let mut message = format!("File not found: {}", file.display());
        if flatpak {
            message.push_str(&format!(
                "\nThe Flatpak cannot read files outside its sandbox. Pass the audio on stdin instead:\n  {FLATPAK_COMMAND} transcribe - < {}",
                shell_quote(&file.display().to_string())
            ));
        }
        return Err(Failure::Input(message));
    }
    if let Some(file) = file.as_ref().filter(|_| !flatpak) {
        let path = std::path::absolute(file).map_err(|e| Failure::Input(e.to_string()))?;
        let mut body = Map::new();
        body.insert("path".into(), json!(path.display().to_string()));
        for (name, value) in transcribe_fields(options) {
            match name {
                "language_hint" => {
                    let hints = body.entry("language_hints").or_insert_with(|| json!([]));
                    if let Value::Array(hints) = hints {
                        hints.push(json!(value));
                    }
                }
                "apply_corrections" => {
                    body.insert(name.into(), json!(false));
                }
                _ => {
                    body.insert(name.into(), json!(value));
                }
            }
        }
        return client.post_json(
            &format!("/v1/transcribe/local-file{query}"),
            &Value::Object(body),
            TRANSCRIBE_TIMEOUT,
        );
    }
    let (audio, filename) = match &file {
        Some(file) => (
            std::fs::read(file).map_err(|e| Failure::Input(format!("{}: {e}", file.display())))?,
            file.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "audio.wav".into()),
        ),
        None => {
            let mut audio = Vec::new();
            io::stdin()
                .lock()
                .take(MAX_BODY as u64 + 1)
                .read_to_end(&mut audio)
                .map_err(|e| Failure::Input(e.to_string()))?;
            (audio, "audio.wav".to_owned())
        }
    };
    if audio.is_empty() {
        return Err(Failure::Input("No data received from stdin.".into()));
    }
    if audio.len() > MAX_BODY {
        return Err(Failure::Input(format!(
            "The audio is larger than {} MiB.",
            MAX_BODY / (1024 * 1024)
        )));
    }
    let boundary = format!(
        "TypeWhisper-{}",
        discovery::new_uuid().map_err(|e| Failure::Input(e.to_string()))?
    );
    let body = multipart(&boundary, &audio, &filename, &transcribe_fields(options));
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let body = client.send(
        "POST",
        &format!("/v1/transcribe{query}"),
        Some((&content_type, &body)),
        TRANSCRIBE_TIMEOUT,
    )?;
    Ok(body)
}

/// The form fields of a transcription, as the macOS tool sends them.
fn transcribe_fields(options: &Options) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    fields.extend(options.language.clone().map(|l| ("language", l)));
    fields.extend(options.hints.iter().map(|h| ("language_hint", h.clone())));
    fields.extend(options.task.clone().map(|t| ("task", t)));
    fields.extend(options.translate_to.clone().map(|t| ("target_language", t)));
    fields.extend(options.engine.clone().map(|e| ("engine", e)));
    fields.extend(options.model.clone().map(|m| ("model", m)));
    if options.no_corrections {
        fields.push(("apply_corrections", "false".into()));
    }
    fields
}

fn multipart(boundary: &str, audio: &[u8], filename: &str, fields: &[(&str, String)]) -> Vec<u8> {
    let filename = filename.replace(['"', '\r', '\n'], "_");
    let mut body = Vec::with_capacity(audio.len() + 1024);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio);
    body.extend_from_slice(b"\r\n");
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// `export <file>`: the backup as the app writes it, into the file or, for
/// `-`, to stdout, which is the way out of the Flatpak's sandbox.
fn export(client: &Client, options: &Options) -> Result<String, Failure> {
    let target = &options.positionals[0];
    let backup = client.send_for_bytes("GET", "/v1/settings/export", None, BACKUP_TIMEOUT)?;
    if serde_json::from_slice::<Value>(&backup).is_err() {
        return Err(Failure::Invalid);
    }
    if target == "-" {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&backup)
            .and_then(|()| stdout.flush())
            .map_err(|e| Failure::Input(e.to_string()))?;
        return Ok(String::new());
    }
    let path = std::path::absolute(target).map_err(|e| Failure::Input(e.to_string()))?;
    if let Err(error) = tw_platform::files::write_private(&path, &backup) {
        let mut message = format!("{}: {error}", path.display());
        if sandbox::in_flatpak() {
            message.push_str(&format!(
                "\nThe Flatpak cannot write files outside its sandbox. Write the backup to stdout instead:\n  {FLATPAK_COMMAND} export - > {}",
                shell_quote(target)
            ));
        }
        return Err(Failure::Input(message));
    }
    Ok(if options.json {
        pretty(&json!({"file": path.display().to_string(), "bytes": backup.len()}))
    } else {
        format!("Exported settings to {}", path.display())
    })
}

/// `import <file>`: the backup in the file or, for `-`, on stdin.
fn import(client: &Client, options: &Options) -> Result<Value, Failure> {
    let source = &options.positionals[0];
    let backup = if source == "-" {
        let mut backup = Vec::new();
        io::stdin()
            .lock()
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut backup)
            .map_err(|e| Failure::Input(e.to_string()))?;
        if backup.is_empty() {
            return Err(Failure::Input("No data received from stdin.".into()));
        }
        backup
    } else {
        let path = Path::new(source);
        if !path.is_file() {
            let mut message = format!("File not found: {source}");
            if sandbox::in_flatpak() {
                message.push_str(&format!(
                    "\nThe Flatpak cannot read files outside its sandbox. Pass the backup on stdin instead:\n  {FLATPAK_COMMAND} import - < {}",
                    shell_quote(source)
                ));
            }
            return Err(Failure::Input(message));
        }
        std::fs::read(path).map_err(|e| Failure::Input(format!("{source}: {e}")))?
    };
    if backup.len() > MAX_BODY {
        return Err(Failure::Input(format!(
            "The backup is larger than {} MiB.",
            MAX_BODY / (1024 * 1024)
        )));
    }
    let mode = if options.replace { "replace" } else { "merge" };
    client.send(
        "POST",
        &format!("/v1/settings/import?mode={mode}"),
        Some(("application/json", &backup)),
        BACKUP_TIMEOUT,
    )
}

/// The result of an import, in the lines of the macOS tool.
fn format_import(result: &Value, json: bool) -> String {
    if json || !result.is_object() {
        return pretty(result);
    }
    let n = |key: &str| result[key].as_u64().unwrap_or(0);
    let mut lines = vec![
        format!(
            "Workflows: {} imported, {} updated, {} skipped",
            n("workflowsImported"),
            n("workflowsUpdated"),
            n("workflowsSkipped")
        ),
        format!(
            "Dictionary: {} imported, {} skipped",
            n("dictionaryImported"),
            n("dictionarySkipped")
        ),
        format!(
            "Snippets: {} imported, {} skipped",
            n("snippetsImported"),
            n("snippetsSkipped")
        ),
        format!(
            "Prompt Actions: {} imported, {} updated, {} skipped",
            n("promptActionsImported"),
            n("promptActionsUpdated"),
            n("promptActionsSkipped")
        ),
        format!(
            "Profiles: {} imported, {} updated, {} skipped",
            n("profilesImported"),
            n("profilesUpdated"),
            n("profilesSkipped")
        ),
        format!(
            "Hotkeys: {} applied, {} skipped",
            n("hotkeysApplied"),
            n("hotkeysSkipped")
        ),
        format!(
            "Plugins: {} installed, {} skipped",
            n("pluginsInstalled"),
            n("pluginsSkipped")
        ),
        format!(
            "History: {} imported, {} skipped as duplicates, {} skipped by retention",
            n("historyImported"),
            n("historySkippedAsDuplicate"),
            n("historySkippedByRetention")
        ),
        format!("Preferences: {} applied", n("preferencesApplied")),
    ];
    if n("historySkippedUnreadableDestination") > 0 {
        lines.push(format!(
            "Warning: {} history entries were skipped because the existing history could not be read.",
            n("historySkippedUnreadableDestination")
        ));
    }
    if result["updateChannelApplied"] == true {
        lines.push("Update channel applied".into());
    }
    if result["pluginsRegistryFetchFailed"] == true {
        lines.push(
            "Warning: The plugin marketplace could not be reached; some plugins may have been skipped."
                .into(),
        );
    }
    if n("preferencesApplied") > 0 {
        lines.push("Restart TypeWhisper for the preferences to take effect.".into());
    }
    lines.join("\n")
}

fn dictation(client: &Client, options: &Options) -> Result<String, Failure> {
    let action = options.positionals[0].as_str();
    let answer = match action {
        "start" => {
            let body = match &options.workflow {
                Some(id) => json!({"workflow_id": id}),
                None => json!({}),
            };
            client.post_json("/v1/dictation/start", &body, TIMEOUT)?
        }
        "stop" => client.post_json("/v1/dictation/stop", &json!({}), TIMEOUT)?,
        "status" => client.get("/v1/dictation/status", TIMEOUT)?,
        _ => client.get(
            &format!(
                "/v1/dictation/transcription?id={}",
                percent_encode(&options.positionals[1])
            ),
            TIMEOUT,
        )?,
    };
    let text = |value: &Value, name: &str| value[name].as_str().unwrap_or_default().to_owned();
    let output = if options.json {
        pretty(&answer)
    } else if action == "status" {
        text(&answer, "state")
    } else if action == "result" && answer["transcription"].is_object() {
        text(&answer["transcription"], "text")
    } else {
        format!("{}: {}", text(&answer, "status"), text(&answer, "id"))
    };
    if action == "result" && answer["status"] == "failed" {
        if options.json {
            println!("{output}");
        }
        let error = text(&answer, "error");
        return Err(Failure::Dictation(if error.is_empty() {
            "Dictation failed.".into()
        } else {
            error
        }));
    }
    Ok(output)
}

/// `history` and `last`, as the Windows tool prints them: an entry a line
/// with its time in UTC, or only the text of the latest.
fn history(client: &Client, options: &Options) -> Result<String, Failure> {
    let action = options.positionals.first().map(String::as_str);
    let last = options.command == "last" || action == Some("last");
    let query = match action {
        Some("search") => options.positionals.get(1),
        _ => options.query.as_ref(),
    };
    let limit = if last { 1 } else { options.limit.unwrap_or(50) };
    let mut path = format!(
        "/v1/history?limit={limit}&offset={}",
        options.offset.unwrap_or(0)
    );
    if let Some(query) = query {
        path.push_str(&format!("&q={}", percent_encode(query)));
    }
    let answer = client.get(&path, TIMEOUT)?;
    Ok(format_history(&answer, options.json, last))
}

fn format_history(answer: &Value, json: bool, last: bool) -> String {
    let Some(entries) = answer["entries"].as_array().filter(|_| !json) else {
        return pretty(answer);
    };
    if entries.is_empty() {
        return "No history entries.".into();
    }
    let text = |value: &Value, name: &str| value[name].as_str().unwrap_or_default().to_owned();
    entries
        .iter()
        .map(|entry| {
            if last {
                text(entry, "text")
            } else {
                // One line per entry: the text's line breaks become spaces.
                let line = text(entry, "text")
                    .split(['\r', '\n'])
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{}  {line}", text(entry, "timestamp"))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// JSON as the macOS tool prints it: indented, with sorted keys.
fn pretty(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sorted(&map[k])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string_pretty(&sorted(value)).unwrap_or_default()
}

fn format_status(status: &Value, json: bool) -> String {
    if json {
        return pretty(status);
    }
    let Some(state) = status["status"].as_str() else {
        return pretty(status);
    };
    let engine = status["engine"].as_str().unwrap_or("unknown");
    let ready = if state == "ready" {
        "Ready"
    } else {
        "No model loaded"
    };
    match status["model"].as_str() {
        Some(model) => format!("{ready} - {engine} ({model})"),
        None => format!("{ready} - {engine}"),
    }
}

fn format_models(models: &Value, json: bool) -> String {
    if json {
        return pretty(models);
    }
    let Some(models) = models["models"].as_array() else {
        return pretty(models);
    };
    if models.is_empty() {
        return "No models available.".into();
    }
    let field = |model: &Value, name: &str| model[name].as_str().unwrap_or_default().to_owned();
    let width = |name: &str, minimum: usize| {
        models
            .iter()
            .map(|m| field(m, name).chars().count())
            .max()
            .unwrap_or(0)
            .max(minimum)
    };
    let (id, engine, name, status) = (
        width("id", 2),
        width("engine", 6),
        width("name", 4),
        width("status", 6),
    );
    let mut lines = vec![
        format!(
            "{:id$}  {:engine$}  {:name$}  STATUS",
            "ID", "ENGINE", "NAME"
        ),
        "-".repeat(id + engine + name + status + 6),
    ];
    for model in models {
        let selected = if model["selected"].as_bool().unwrap_or(false) {
            " *"
        } else {
            ""
        };
        lines.push(format!(
            "{:id$}  {:engine$}  {:name$}  {}{selected}",
            field(model, "id"),
            field(model, "engine"),
            field(model, "name"),
            field(model, "status"),
        ));
    }
    lines.join("\n")
}

fn format_transcription(result: &Value, json: bool) -> String {
    match result["text"].as_str() {
        Some(text) if !json => text.to_owned(),
        _ => pretty(result),
    }
}

/// The engine or model IDs for the completion scripts.
fn complete_ids(models: &Value, kind: &str, engine: Option<&str>) -> Vec<String> {
    let engine = engine.map(str::trim).filter(|e| !e.is_empty());
    let mut ids: Vec<String> = Vec::new();
    for model in models["models"].as_array().into_iter().flatten() {
        let id = match kind {
            "engines" => model["engine"].as_str(),
            "models" if engine.is_none_or(|e| model["engine"] == e) => model["id"].as_str(),
            _ => None,
        };
        if let Some(id) = id
            && !ids.iter().any(|i| i == id)
        {
            ids.push(id.to_owned());
        }
    }
    ids
}

fn shell_quote(text: &str) -> String {
    if text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

fn usage() -> String {
    let command = if sandbox::in_flatpak() {
        FLATPAK_COMMAND
    } else {
        "typewhisper"
    };
    let mut usage = format!(
        "Usage: {command} <command> [options]

Without a command, {command} opens TypeWhisper. Its options:
  --background             Start without the window, as at login
  --settings               Open the settings window
  --page <name>            Open a page, such as dictation or hotkeys
  --dashboard              Open Home
  --statistics             Open Statistics
  --dictionary             Open Dictionary
  --snippets               Open Snippets
  --sync-backup            Open Backup & Restore under Advanced
  --history [<id>]         Open History, or the entry with this ID
  --setup                  Open the setup wizard
  --account                Show About TypeWhisper
  --files                  Open File Transcription
  <file>...                Open File Transcription with these files
  --transcribe-file <file> The same, as on Windows

Commands:
  transcribe <file>        Transcribe an audio file (or - for stdin)
  status                   Show server status
  models [list]            List available models
  dictation start          Start a dictation that inserts its text
  dictation stop|status    Stop the dictation or show its state
  dictation result <id>    Get a dictation session result
  history [search <query>] List history; --query, --limit, --offset
  history last | last      Show the latest history entry
  export <file>            Export a settings backup as JSON (- for stdout)
  import <file>            Import all settings from a JSON backup (- for stdin)
  completions <shell>      Print a completion script for bash, zsh or fish

Global options:
  --port <N>               Server port (default: auto-detect)
  --api-token <TOKEN>      API bearer token (default: auto-detect)
  --json                   Output as JSON
  --help, -h               Show help
  --version                Show version

Dictation options:
  --workflow <id>          Run this workflow on the dictation, whatever its trigger

History options:
  --query <text>           Filter history
  --limit <N>              Maximum entries, 0-200 (default: 50)
  --offset <N>             Skip entries (default: 0)

Import options:
  --replace                Overwrite workflows with the same name (default: only
                           add new items)

Transcribe options:
  --language <code>        Source language (e.g. en, de)
  --language-hint <code>   Repeatable ordered language hint; non-hint engines use the first
  --task <task>            transcribe (default) or translate
  --translate-to <code>    Target language for translation
  --engine <id>            The engine in use (others are not available yet)
  --model <id>             The model in use (others are not available yet)
  --await-download         Wait for the engine's model instead of failing with 409
  --no-corrections         Return raw transcription text without Dictionary Corrections

The command line tool needs the API server: turn it on in TypeWhisper under
Advanced.

Examples:
  {command} status
  {command} models
"
    );
    if sandbox::in_flatpak() {
        usage.push_str(&format!(
            "  {command} transcribe - < recording.wav
  {command} transcribe - --language de --json < recording.wav
  {command} export - > typewhisper-settings.json
  {command} import - --replace < typewhisper-settings.json
  {command} completions bash > ~/.local/share/bash-completion/completions/typewhisper

The Flatpak cannot read or write files outside its sandbox, so audio and
backups go through stdin and stdout.
For a shorter command, add this alias to your shell's startup file:
  alias typewhisper='{FLATPAK_COMMAND}'
"
        ));
    } else {
        usage.push_str(&format!(
            "  {command} transcribe recording.wav
  {command} transcribe recording.wav --language de --json
  {command} transcribe recording.wav --language-hint de --language-hint en
  {command} transcribe - < audio.wav
  cat audio.wav | {command} transcribe -
  {command} dictation start
  {command} export typewhisper-settings.json
  {command} import typewhisper-settings.json --replace
  {command} completions fish > ~/.config/fish/completions/typewhisper.fish
"
        ));
    }
    usage
}

/// The completion scripts, from those of the macOS tool, for the commands
/// this tool has. They complete engines and models through `__complete`.
fn completions(shell: &str) -> Option<&'static str> {
    match shell {
        "bash" => Some(BASH),
        "zsh" => Some(ZSH),
        "fish" => Some(FISH),
        _ => None,
    }
}

const BASH: &str = r#"# bash completion for typewhisper
# Install: add  eval "$(typewhisper completions bash)"  to ~/.bashrc

_typewhisper_dynamic() {
    local -a extra=()
    local i word
    for ((i = 1; i < COMP_CWORD; i++)); do
        word="${COMP_WORDS[i]}"
        case "$word" in
            --port|--api-token) extra+=("$word" "${COMP_WORDS[i+1]}") ;;
            --engine) [[ "$1" == models ]] && extra+=(--engine "${COMP_WORDS[i+1]}") ;;
        esac
    done
    command "${COMP_WORDS[0]}" __complete "$1" ${extra[@]+"${extra[@]}"} 2>/dev/null
}

_typewhisper_files() {
    local file
    compopt -o filenames
    COMPREPLY=()
    while IFS= read -r file; do
        COMPREPLY+=("$file")
    done < <(compgen -f -- "$cur")
}

_typewhisper() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    local prev="${COMP_WORDS[COMP_CWORD-1]}"
    local IFS=$' \t\n'
    COMPREPLY=()

    case "$prev" in
        --port|--api-token|--language|--language-hint|--translate-to|--workflow|--query|--limit|--offset) return 0 ;;
        --transcribe-file) _typewhisper_files; return 0 ;;
        --task) COMPREPLY=($(compgen -W "transcribe translate" -- "$cur")); return 0 ;;
        --engine) COMPREPLY=($(compgen -W "$(_typewhisper_dynamic engines)" -- "$cur")); return 0 ;;
        --model) COMPREPLY=($(compgen -W "$(_typewhisper_dynamic models)" -- "$cur")); return 0 ;;
    esac

    local cmd="" i word
    local -a positionals=()
    for ((i = 1; i < COMP_CWORD; i++)); do
        word="${COMP_WORDS[i]}"
        case "$word" in
            --port|--api-token|--language|--language-hint|--task|--translate-to|--engine|--model|--workflow|--query|--limit|--offset|--page|--transcribe-file) ((i++)) ;;
            -?*) ;;
            *) if [[ -z "$cmd" ]]; then cmd="$word"; else positionals+=("$word"); fi ;;
        esac
    done

    local npos=${#positionals[@]}
    local opts="--port --api-token --json --help --version"
    case "$cmd" in
        "")
            if [[ "$cur" != -* ]]; then
                COMPREPLY=($(compgen -W "transcribe status models dictation history last export import completions" -- "$cur"))
                return 0
            fi
            opts="$opts --background --settings --page --dashboard --statistics --dictionary --snippets --sync-backup --history --setup --account --files --transcribe-file"
            ;;
        transcribe)
            opts="$opts --language --language-hint --task --translate-to --engine --model --await-download --no-corrections"
            if [[ "$cur" != -* && $npos -eq 0 ]]; then _typewhisper_files; return 0; fi
            ;;
        models)
            if [[ "$cur" != -* && $npos -eq 0 ]]; then COMPREPLY=($(compgen -W "list" -- "$cur")); return 0; fi
            ;;
        dictation)
            if [[ "$cur" != -* && $npos -eq 0 ]]; then COMPREPLY=($(compgen -W "start stop status result" -- "$cur")); return 0; fi
            [[ "${positionals[0]}" == start ]] && opts="$opts --workflow"
            ;;
        history)
            if [[ "$cur" != -* && $npos -eq 0 ]]; then COMPREPLY=($(compgen -W "search last" -- "$cur")); return 0; fi
            [[ "${positionals[0]}" != last ]] && opts="$opts --query --limit --offset"
            ;;
        export|import)
            [[ "$cmd" == import ]] && opts="$opts --replace"
            if [[ "$cur" != -* && $npos -eq 0 ]]; then _typewhisper_files; return 0; fi
            ;;
        completions)
            if [[ "$cur" != -* && $npos -eq 0 ]]; then COMPREPLY=($(compgen -W "bash zsh fish" -- "$cur")); fi
            return 0
            ;;
    esac

    if [[ "$cur" == -* ]]; then
        COMPREPLY=($(compgen -W "$opts" -- "$cur"))
    fi
}

complete -F _typewhisper typewhisper
"#;

const ZSH: &str = r#"#compdef typewhisper
# zsh completion for typewhisper
# Install: add  eval "$(typewhisper completions zsh)"  to ~/.zshrc after compinit,
# or save it as _typewhisper in a directory on your $fpath.

_typewhisper_dynamic() {
  local -a extra
  local i
  for (( i = 2; i < CURRENT; i++ )); do
    case ${words[i]} in
      --port|--api-token) extra+=(${words[i]} ${(Q)words[i+1]}) ;;
      --engine) [[ $1 == models ]] && extra+=(--engine ${(Q)words[i+1]}) ;;
    esac
  done
  ${(Q)words[1]} __complete $1 $extra 2>/dev/null
}

_typewhisper() {
  local cur=${words[CURRENT]} prev=${words[CURRENT-1]}
  local -a ids

  case $prev in
    --port) _message 'port number'; return ;;
    --api-token) _message 'API token'; return ;;
    --language|--language-hint|--translate-to) _message 'language code'; return ;;
    --workflow) _message 'workflow ID'; return ;;
    --query) _message 'search text'; return ;;
    --limit|--offset) _message 'number'; return ;;
    --page) _message 'page name'; return ;;
    --transcribe-file) _files; return ;;
    --task) compadd transcribe translate; return ;;
    --engine) ids=(${(f)"$(_typewhisper_dynamic engines)"}); compadd -a ids; return ;;
    --model) ids=(${(f)"$(_typewhisper_dynamic models)"}); compadd -a ids; return ;;
  esac

  local cmd i
  local -a positionals
  for (( i = 2; i < CURRENT; i++ )); do
    case ${words[i]} in
      --port|--api-token|--language|--language-hint|--task|--translate-to|--engine|--model|--workflow|--query|--limit|--offset|--page|--transcribe-file) (( i++ )) ;;
      -?*) ;;
      *) if [[ -z $cmd ]]; then cmd=${words[i]}; else positionals+=(${words[i]}); fi ;;
    esac
  done

  local -a opts=(
    '--port:Server port (default: auto-detect)'
    '--api-token:API bearer token (default: auto-detect)'
    '--json:Output as JSON'
    '--help:Show help'
    '--version:Show version'
  )

  case $cmd in
    '')
      if [[ $cur != -* ]]; then
        local -a commands=(
          'transcribe:Transcribe an audio file (or - for stdin)'
          'status:Show server status'
          'models:List available models'
          'dictation:Start, stop or check a dictation'
          'history:List or search history'
          'last:Show the latest history entry'
          'export:Export a settings backup as JSON'
          'import:Import all settings from a JSON backup'
          'completions:Print a shell completion script'
        )
        _describe -t commands 'typewhisper command' commands
        return
      fi
      opts+=(
        '--background:Start without opening the window'
        '--settings:Open the settings window'
        '--page:Open a page, such as dictation or hotkeys'
        '--dashboard:Open Home'
        '--statistics:Open Statistics'
        '--dictionary:Open Dictionary'
        '--snippets:Open Snippets'
        '--sync-backup:Open Backup & Restore under Advanced'
        '--history:Open History, or the entry with the ID that follows'
        '--setup:Open the setup wizard'
        '--account:Show About TypeWhisper'
        '--files:Open File Transcription'
        '--transcribe-file:Open File Transcription with this file'
      )
      ;;
    transcribe)
      opts+=(
        '--language:Source language (e.g. en, de)'
        '--language-hint:Repeatable ordered language hint'
        '--task:transcribe (default) or translate'
        '--translate-to:Target language for translation'
        '--engine:The engine in use'
        '--model:The model in use'
        '--await-download:Wait for the engine to restore or download its model'
        '--no-corrections:Return raw text without Dictionary Corrections'
      )
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then _files; return; fi
      ;;
    models)
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then
        local -a actions=('list:List available models')
        _describe -t actions 'models action' actions
        return
      fi
      ;;
    dictation)
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then
        local -a actions=(
          'start:Start a dictation'
          'stop:Stop the dictation'
          'status:Show the dictation state'
          'result:Get a dictation session result'
        )
        _describe -t actions 'dictation action' actions
        return
      fi
      [[ ${positionals[1]} == start ]] && opts+=('--workflow:Workflow ID')
      ;;
    history)
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then
        local -a actions=(
          'search:Search history'
          'last:Show the latest history entry'
        )
        _describe -t actions 'history action' actions
        return
      fi
      [[ ${positionals[1]} != last ]] && opts+=(
        '--query:Filter history'
        '--limit:Maximum entries, 0-200 (default: 50)'
        '--offset:Skip entries (default: 0)'
      )
      ;;
    export|import)
      [[ $cmd == import ]] && opts+=('--replace:Overwrite workflows with the same name')
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then _files; return; fi
      ;;
    completions)
      if [[ $cur != -* && ${#positionals} -eq 0 ]]; then compadd bash zsh fish; fi
      return
      ;;
  esac

  if [[ $cur == -* ]]; then
    _describe -t options 'option' opts
  fi
}

if [[ $zsh_eval_context[-1] == loadautofunc ]]; then
  _typewhisper "$@"
else
  compdef _typewhisper typewhisper
fi
"#;

const FISH: &str = r#"# fish completion for typewhisper
# Install: typewhisper completions fish > ~/.config/fish/completions/typewhisper.fish

function __typewhisper_positionals
    set -l tokens (commandline -opc)
    set -e tokens[1]
    set -l skip 0
    for token in $tokens
        if test $skip -eq 1
            set skip 0
            continue
        end
        switch $token
            case --port --api-token --language --language-hint --task --translate-to --engine --model --workflow --query --limit --offset --page --transcribe-file
                set skip 1
            case -
                echo $token
            case '-*'
            case '*'
                echo $token
        end
    end
end

# True when the command and positional arguments so far are exactly $argv.
function __typewhisper_at
    set -l positionals (__typewhisper_positionals)
    test "$positionals" = "$argv"
end

# True when the command is one of $argv.
function __typewhisper_cmd
    set -l positionals (__typewhisper_positionals)
    test (count $positionals) -ge 1; and contains -- $positionals[1] $argv
end

# True when the command is $argv[1] and its first argument is one of $argv[2..].
function __typewhisper_sub
    set -l positionals (__typewhisper_positionals)
    test (count $positionals) -ge 2; and test $positionals[1] = $argv[1]; and contains -- $positionals[2] $argv[2..-1]
end

function __typewhisper_dynamic
    set -l tokens (commandline -opc)
    set -l extra
    set -l i 1
    while test $i -lt (count $tokens)
        set i (math $i + 1)
        switch $tokens[$i]
            case --port --api-token
                set -a extra $tokens[$i] $tokens[(math $i + 1)]
            case --engine
                if test "$argv[1]" = models
                    set -a extra --engine $tokens[(math $i + 1)]
                end
        end
    end
    command $tokens[1] __complete $argv[1] $extra 2>/dev/null
end

complete -c typewhisper -f

complete -c typewhisper -l port -x -d 'Server port (default: auto-detect)'
complete -c typewhisper -l api-token -x -d 'API bearer token (default: auto-detect)'
complete -c typewhisper -l json -d 'Output as JSON'
complete -c typewhisper -s h -l help -d 'Show help'
complete -c typewhisper -l version -d 'Show version'
complete -c typewhisper -n '__typewhisper_at' -l background -d 'Start without opening the window'
complete -c typewhisper -n '__typewhisper_at' -l settings -d 'Open the settings window'
complete -c typewhisper -n '__typewhisper_at' -l page -x -d 'Open a page, such as dictation or hotkeys'
complete -c typewhisper -n '__typewhisper_at' -l dashboard -d 'Open Home'
complete -c typewhisper -n '__typewhisper_at' -l statistics -d 'Open Statistics'
complete -c typewhisper -n '__typewhisper_at' -l dictionary -d 'Open Dictionary'
complete -c typewhisper -n '__typewhisper_at' -l snippets -d 'Open Snippets'
complete -c typewhisper -n '__typewhisper_at' -l sync-backup -d 'Open Backup & Restore under Advanced'
complete -c typewhisper -n '__typewhisper_at' -l history -d 'Open History, or the entry with the ID that follows'
complete -c typewhisper -n '__typewhisper_at' -l setup -d 'Open the setup wizard'
complete -c typewhisper -n '__typewhisper_at' -l account -d 'Show About TypeWhisper'
complete -c typewhisper -n '__typewhisper_at' -l files -d 'Open File Transcription'
complete -c typewhisper -n '__typewhisper_at' -l transcribe-file -r -F -d 'Open File Transcription with this file'

complete -c typewhisper -n '__typewhisper_at' -a transcribe -d 'Transcribe an audio file (or - for stdin)'
complete -c typewhisper -n '__typewhisper_at' -a status -d 'Show server status'
complete -c typewhisper -n '__typewhisper_at' -a models -d 'List available models'
complete -c typewhisper -n '__typewhisper_at' -a dictation -d 'Start, stop or check a dictation'
complete -c typewhisper -n '__typewhisper_at' -a history -d 'List or search history'
complete -c typewhisper -n '__typewhisper_at' -a last -d 'Show the latest history entry'
complete -c typewhisper -n '__typewhisper_at' -a export -d 'Export a settings backup as JSON'
complete -c typewhisper -n '__typewhisper_at' -a import -d 'Import all settings from a JSON backup'
complete -c typewhisper -n '__typewhisper_at' -a completions -d 'Print a shell completion script'

complete -c typewhisper -n '__typewhisper_at transcribe' -F
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l language -x -d 'Source language (e.g. en, de)'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l language-hint -x -d 'Repeatable ordered language hint'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l task -x -a 'transcribe translate' -d 'transcribe (default) or translate'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l translate-to -x -d 'Target language for translation'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l await-download -d 'Wait for the engine to restore or download its model'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l no-corrections -d 'Return raw text without Dictionary Corrections'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l engine -x -a '(__typewhisper_dynamic engines)' -d 'Engine ID'
complete -c typewhisper -n '__typewhisper_cmd transcribe' -l model -x -a '(__typewhisper_dynamic models)' -d 'Model ID'

complete -c typewhisper -n '__typewhisper_at models' -a list -d 'List available models'

complete -c typewhisper -n '__typewhisper_at dictation' -a start -d 'Start a dictation'
complete -c typewhisper -n '__typewhisper_at dictation' -a stop -d 'Stop the dictation'
complete -c typewhisper -n '__typewhisper_at dictation' -a status -d 'Show the dictation state'
complete -c typewhisper -n '__typewhisper_at dictation' -a result -d 'Get a dictation session result'
complete -c typewhisper -n '__typewhisper_sub dictation start' -l workflow -x -d 'Workflow ID'

complete -c typewhisper -n '__typewhisper_at history' -a search -d 'Search history'
complete -c typewhisper -n '__typewhisper_at history' -a last -d 'Show the latest history entry'
complete -c typewhisper -n '__typewhisper_cmd history; and not __typewhisper_sub history last' -l query -x -d 'Filter history'
complete -c typewhisper -n '__typewhisper_cmd history; and not __typewhisper_sub history last' -l limit -x -d 'Maximum entries, 0-200 (default: 50)'
complete -c typewhisper -n '__typewhisper_cmd history; and not __typewhisper_sub history last' -l offset -x -d 'Skip entries (default: 0)'

complete -c typewhisper -n '__typewhisper_at export; or __typewhisper_at import' -F
complete -c typewhisper -n '__typewhisper_cmd import' -l replace -d 'Overwrite workflows with the same name'

complete -c typewhisper -n '__typewhisper_at completions' -a 'bash zsh fish'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Parsed, String> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        Options::parse(&args)
    }

    fn options(args: &[&str]) -> Options {
        match parse(args) {
            Ok(Parsed::Run(options)) => *options,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn tells_commands_from_starting_the_app() {
        // The files that exist here: `status` is a file and a command.
        let files = ["a.wav", "status"];
        let wanted = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            wanted_with(&args, |path| files.iter().any(|f| Path::new(f) == path))
        };
        assert!(wanted(&["typewhisper", "status"]));
        assert!(wanted(&["typewhisper", "--json", "status"]));
        assert!(wanted(&["typewhisper", "--port=8979", "models"]));
        assert!(wanted(&["typewhisper", "--help"]));
        assert!(wanted(&["typewhisper", "help"]));
        assert!(!wanted(&["typewhisper"]));
        assert!(!wanted(&["typewhisper", "--background"]));
        assert!(!wanted(&["typewhisper", "--version"]));
        assert!(wanted(&["typewhisper", "history"]));
        assert!(wanted(&["typewhisper", "last"]));
        assert!(wanted(&["typewhisper", "audio"]));
        assert!(wanted(&["typewhisper", "nonsense"]));
        // The app's options and files, as Open With passes them.
        for app in [
            &["typewhisper", "--page", "dictation"][..],
            &["typewhisper", "--page=dictation"],
            &["typewhisper", "--history"],
            &[
                "typewhisper",
                "--history",
                "5F0C1C8E-2B8E-4C5A-9D55-0A1B2C3D4E5F",
            ],
            &["typewhisper", "--setup"],
            &["typewhisper", "--settings"],
            &["typewhisper", "--dashboard"],
            &["typewhisper", "--account"],
            &["typewhisper", "--files", "a.wav"],
            &["typewhisper", "--transcribe-file", "missing.wav"],
            // GLib's own help, with the app's options and those of GTK.
            &["typewhisper", "--help-all"],
            &["typewhisper", "--", "status"],
            &["typewhisper", "a.wav"],
            &["typewhisper", "a.wav", "b.wav"],
            &["typewhisper", "./status"],
            &["typewhisper", "/home/user/Recordings/talk.ogg"],
            &["typewhisper", "/home/user/missing.wav"],
        ] {
            assert!(!wanted(app), "{app:?}");
        }
    }

    #[test]
    fn help_names_the_commands_and_the_options_of_the_app() {
        let usage = usage();
        let commands = COMMANDS
            .iter()
            .filter(|c| !matches!(**c, "help" | "__complete"));
        for command in commands {
            let named = usage.contains(&format!("\n  {command} "))
                || usage.contains(&format!("| {command} "));
            assert!(named, "{command}");
        }
        let background = tw_platform::autostart::BACKGROUND_OPTION.trim_start_matches('-');
        let options = crate::launch::option_names().chain([background]);
        for option in options {
            let option = format!("--{option}");
            assert!(usage.contains(&format!("\n  {option} ")), "{option}");
            for script in [BASH, ZSH, FISH] {
                let named = script.contains(&format!("{option} "))
                    || script.contains(&format!("{option}\""))
                    || script.contains(&format!("'{option}:"))
                    || script.contains(&format!("-l {} ", &option[2..]));
                assert!(
                    named,
                    "{option} in {}",
                    &script[..script.find('\n').unwrap()]
                );
            }
        }
    }

    #[test]
    fn takes_a_name_that_is_not_utf8_for_a_file() {
        use std::os::unix::ffi::OsStringExt;
        let args = |word: &[u8]| {
            vec![
                OsString::from("typewhisper"),
                OsString::from_vec(word.to_vec()),
            ]
        };
        // A Latin-1 name in the current folder goes to File Transcription,
        // found or not, and is never taken for a mistyped command.
        let reunion = args(b"r\xe9union.wav");
        assert!(!wanted_with(&reunion, |path| path == Path::new(&reunion[1])));
        assert!(!wanted_with(&reunion, |_| false));
        // An option of the tool with such a value still goes to the tool.
        assert!(wanted_with(&args(b"--port=\xff"), |_| false));
    }

    #[test]
    fn reads_the_options_of_the_other_tools() {
        let o = options(&[
            "--json",
            "transcribe",
            "a.wav",
            "--language-hint",
            "de",
            "--language-hint=en",
            "--port",
            "8979",
            "--no-corrections",
        ]);
        assert_eq!(o.command, "transcribe");
        assert_eq!(o.positionals, ["a.wav"]);
        assert_eq!(o.hints, ["de", "en"]);
        assert_eq!(o.port, Some(8979));
        assert!(o.json && o.no_corrections);
        assert_eq!(
            transcribe_fields(&o),
            [
                ("language_hint", "de".to_owned()),
                ("language_hint", "en".to_owned()),
                ("apply_corrections", "false".to_owned()),
            ]
        );
        assert_eq!(parse(&["help"]), Ok(Parsed::Help));
        assert_eq!(parse(&["status", "-h"]), Ok(Parsed::Help));
        assert_eq!(
            options(&[
                "dictation",
                "result",
                "5F0C1C8E-2B8E-4C5A-9D55-0A1B2C3D4E5F"
            ])
            .positionals[0],
            "result"
        );
        let o = options(&["import", "backup.json", "--replace"]);
        assert_eq!(o.positionals, ["backup.json"]);
        assert!(o.replace);
        assert_eq!(options(&["export", "-"]).positionals, ["-"]);
    }

    #[test]
    fn refuses_what_does_not_fit_the_command() {
        for args in [
            &["status", "extra"][..],
            &["models", "load"],
            &["dictation"],
            &["dictation", "result", "nope"],
            &["status", "--language", "de"],
            &["transcribe", "--language", "de", "--language-hint", "en"],
            &["transcribe", "--task", "summarize"],
            &["transcribe", "--port", "x"],
            &["history", "list"],
            &["history", "search"],
            &["history", "last", "--limit", "1"],
            &["last", "--query", "a"],
            &["last", "extra"],
            &["audio"],
            &["nonsense"],
            &["transcribe", "--unknown"],
            &["export", "a.json", "--replace"],
            &["import", "a.json", "b.json"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        // The messages of the macOS tool.
        assert_eq!(
            parse(&["export"]),
            Err("export requires exactly one output file.".into())
        );
        assert_eq!(
            parse(&["import", "--replace"]),
            Err("import requires exactly one input file.".into())
        );
    }

    #[test]
    fn reads_the_history_commands_of_the_windows_tool() {
        let o = options(&["history", "search", "team meeting", "--limit", "5"]);
        assert_eq!(o.positionals, ["search", "team meeting"]);
        assert_eq!(o.limit, Some(5));
        let o = options(&["history", "--query=notes", "--offset", "10", "--limit=0"]);
        assert_eq!(o.query.as_deref(), Some("notes"));
        assert_eq!((o.limit, o.offset), (Some(0), Some(10)));
        assert!(parse(&["history", "last", "--json"]).is_ok());
        assert!(parse(&["last", "--port", "8978"]).is_ok());
        for (args, message) in [
            (
                &["history", "list"][..],
                "Invalid command or arguments for 'history'. Run typewhisper --help for usage.",
            ),
            (
                &["history", "--limit", "201"],
                "--limit requires a number between 0 and 200.",
            ),
            (
                &["history", "--limit", "-1"],
                "--limit requires a number between 0 and 200.",
            ),
            (
                &["history", "--limit"],
                "--limit requires a number between 0 and 200.",
            ),
            (
                &["history", "--offset", "-1"],
                "--offset requires a nonnegative integer.",
            ),
            (
                &["history", "--offset", "x"],
                "--offset requires a nonnegative integer.",
            ),
            (&["history", "--query"], "--query requires a value."),
            (
                &["history", "last", "--offset", "1"],
                "--offset is not valid for this command.",
            ),
            (
                &["last", "--limit", "3"],
                "--limit is not valid for this command.",
            ),
            (
                &["history", "search", "a", "--query", "b"],
                "Use either history search <query> or --query.",
            ),
        ] {
            assert_eq!(parse(args), Err(message.into()), "{args:?}");
        }
    }

    #[test]
    fn prints_history_as_the_windows_tool_does() {
        let answer = json!({
            "entries": [
                {"id": "B", "text": "Hello there.", "timestamp": "2026-12-08T09:30:00Z"},
                {"id": "A", "text": "$5", "timestamp": "2026-12-07T18:00:05Z"},
            ],
            "total": 2, "limit": 50, "offset": 0,
        });
        assert_eq!(
            format_history(&answer, false, false),
            "2026-12-08T09:30:00Z  Hello there.\n2026-12-07T18:00:05Z  $5"
        );
        assert_eq!(format_history(&answer, false, true), "Hello there.\n$5");
        assert!(format_history(&answer, true, false).starts_with("{\n  \"entries\""));
        let lines = json!({"entries": [
            {"timestamp": "2026-12-08T09:30:00Z", "text": "First\nSecond\r\nThird\rFourth\n\nFifth"},
        ], "total": 1, "limit": 50, "offset": 0});
        assert_eq!(
            format_history(&lines, false, false),
            "2026-12-08T09:30:00Z  First Second Third Fourth Fifth"
        );
        assert_eq!(
            format_history(&lines, false, true),
            "First\nSecond\r\nThird\rFourth\n\nFifth"
        );
        let empty = json!({"entries": [], "total": 0, "limit": 50, "offset": 0});
        assert_eq!(format_history(&empty, false, false), "No history entries.");
        assert_eq!(format_history(&empty, false, true), "No history entries.");
    }

    #[test]
    fn prints_what_the_macos_tool_prints() {
        let status = json!({"status": "ready", "engine": "whisper", "model": "base"});
        assert_eq!(format_status(&status, false), "Ready - whisper (base)");
        assert_eq!(
            format_status(&json!({"status": "no_model"}), false),
            "No model loaded - unknown"
        );
        let models = json!({"models": [
            {"id": "base", "engine": "whisper", "name": "Base", "status": "ready", "selected": true},
            {"id": "large-v3", "engine": "whisper", "name": "Large", "status": "ready", "selected": false},
        ]});
        assert_eq!(
            format_models(&models, false),
            "ID        ENGINE   NAME   STATUS\n\
             --------------------------------\n\
             base      whisper  Base   ready *\n\
             large-v3  whisper  Large  ready"
        );
        assert_eq!(
            format_transcription(&json!({"text": "Hello", "duration": 1.0}), false),
            "Hello"
        );
        assert_eq!(
            pretty(&json!({"b": 1, "a": {"d": 2, "c": 3}})),
            "{\n  \"a\": {\n    \"c\": 3,\n    \"d\": 2\n  },\n  \"b\": 1\n}"
        );
        assert_eq!(complete_ids(&models, "engines", None), ["whisper"]);
        assert_eq!(
            complete_ids(&models, "models", Some("whisper")),
            ["base", "large-v3"]
        );
        assert!(complete_ids(&models, "models", Some("groq")).is_empty());
        let result = json!({
            "workflowsImported": 2, "workflowsUpdated": 1, "workflowsSkipped": 0,
            "dictionaryImported": 3, "dictionarySkipped": 1,
            "snippetsImported": 0, "snippetsSkipped": 2,
            "promptActionsImported": 0, "promptActionsUpdated": 0, "promptActionsSkipped": 1,
            "profilesImported": 0, "profilesUpdated": 0, "profilesSkipped": 1,
            "hotkeysApplied": 0, "hotkeysSkipped": 2,
            "pluginsInstalled": 0, "pluginsSkipped": 2,
            "historyImported": 5, "historySkippedAsDuplicate": 1,
            "historySkippedByRetention": 4, "historySkippedUnreadableDestination": 0,
            "preferencesApplied": 17, "updateChannelApplied": false,
            "pluginsRegistryFetchFailed": false,
        });
        assert_eq!(
            format_import(&result, false),
            "Workflows: 2 imported, 1 updated, 0 skipped\n\
             Dictionary: 3 imported, 1 skipped\n\
             Snippets: 0 imported, 2 skipped\n\
             Prompt Actions: 0 imported, 0 updated, 1 skipped\n\
             Profiles: 0 imported, 0 updated, 1 skipped\n\
             Hotkeys: 0 applied, 2 skipped\n\
             Plugins: 0 installed, 2 skipped\n\
             History: 5 imported, 1 skipped as duplicates, 4 skipped by retention\n\
             Preferences: 17 applied\n\
             Restart TypeWhisper for the preferences to take effect."
        );
        assert_eq!(format_import(&result, true), pretty(&result));
    }

    #[test]
    fn explains_failures_with_the_exit_codes_of_the_other_tools() {
        assert_eq!(Failure::Input("x".into()).code(), 1);
        assert_eq!(Failure::Connection(8978).code(), 2);
        let server = Failure::Server {
            status: 409,
            message: "Dictation is not idle".into(),
        };
        assert_eq!(server.code(), 3);
        assert_eq!(
            server.message(),
            "Error: Server returned 409 - Dictation is not idle"
        );
        assert!(Failure::Connection(8978).message().contains("port 8978"));
    }

    #[test]
    fn reads_responses_and_builds_uploads() {
        let answer = b"HTTP/1.1 409 Conflict\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        assert_eq!(parse_response(answer), Some((409, &b"{}"[..])));
        assert_eq!(parse_response(b"garbage"), None);
        let body = multipart("B", b"RIFF", "a\".wav", &[("language", "de".into())]);
        let parts = crate::api::http::parse_multipart(&body, "B");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].filename.as_deref(), Some("a_.wav"));
        assert_eq!(parts[0].data, b"RIFF");
        assert_eq!(parts[1].data, b"de");
        assert_eq!(shell_quote("/tmp/a b.wav"), "'/tmp/a b.wav'");
    }

    #[test]
    fn talks_to_a_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\n\r\n{\"status\":\"idle\"}")
                .unwrap();
            request
        });
        let client = Client {
            port,
            token: Some("secret".into()),
        };
        let answer = client.get("/v1/dictation/status", TIMEOUT).unwrap();
        assert_eq!(answer, json!({"status": "idle"}));
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /v1/dictation/status HTTP/1.1\r\n"));
        assert!(request.contains("Authorization: Bearer secret\r\n"));

        // A search goes in the query, as on Windows.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = vec![0; 4096];
                let read = stream.read(&mut request).unwrap();
                requests.push(String::from_utf8_lossy(&request[..read]).into_owned());
                let body = br#"{"entries":[{"text":"Hi","timestamp":"2026-12-08T09:30:00Z"}]}"#;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
            requests
        });
        let client = Client { port, token: None };
        let o = options(&["history", "search", "a&b c", "--offset", "3"]);
        assert_eq!(history(&client, &o), Ok("2026-12-08T09:30:00Z  Hi".into()));
        assert_eq!(history(&client, &options(&["last"])), Ok("Hi".into()));
        let requests = server.join().unwrap();
        assert!(
            requests[0].starts_with("GET /v1/history?limit=50&offset=3&q=a%26b%20c HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        assert!(requests[1].starts_with("GET /v1/history?limit=1&offset=0 HTTP/1.1\r\n"));

        // A backup goes as the app wrote it; an import as the file is.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for answer in [
                &b"{\"b\": 1.0, \"a\": 2}"[..],
                b"{\"preferencesApplied\": 0}",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                // The head, then as much body as it announces.
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap();
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .map_or(0, |l| l.parse::<usize>().unwrap());
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8_lossy(&request).into_owned());
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    answer.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(answer).unwrap();
            }
            requests
        });
        let dir = std::env::temp_dir().join(format!("tw-cli-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("backup.json");
        let client = Client { port, token: None };
        let mut o = options(&["export", file.to_str().unwrap()]);
        assert_eq!(
            export(&client, &o),
            Ok(format!("Exported settings to {}", file.display()))
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"b\": 1.0, \"a\": 2}");
        o.command = "import".into();
        o.replace = true;
        assert_eq!(import(&client, &o), Ok(json!({"preferencesApplied": 0})));
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /v1/settings/export HTTP/1.1\r\n"));
        assert!(requests[1].starts_with("POST /v1/settings/import?mode=replace HTTP/1.1\r\n"));
        assert!(requests[1].ends_with("\r\n\r\n{\"b\": 1.0, \"a\": 2}"));
        o.positionals = vec![dir.join("missing.json").display().to_string()];
        assert!(matches!(import(&client, &o), Err(Failure::Input(_))));
        let _ = std::fs::remove_dir_all(dir);

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let client = Client { port, token: None };
        assert_eq!(
            client.get("/v1/status", TIMEOUT),
            Err(Failure::Connection(port))
        );
    }
}
