//! Finds installed plugins and runs each as its own process.
//!
//! Plugins live in one folder each, with `manifest.json` at the root. They come
//! from four places, searched in this order, see [`Origin`]:
//!
//! 1. folders in `$TYPEWHISPER_PLUGIN_PATH` (colon-separated, for development),
//! 2. the user's plugin folder, filled by the in-app catalog,
//! 3. Flatpak extensions, each mounted at `/app/plugins/<Name>` with the
//!    plugin folder inside,
//! 4. distribution packages under `/usr/lib/typewhisper/plugins`.
//!
//! A plugin that needs a newer TypeWhisper or another processor is listed with
//! the reason, see [`Incompatible`], so that its page can say why it does not
//! run. For the same plugin ID a compatible copy wins, then the highest
//! version; on a tie a system copy wins.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tw_plugin_protocol::{
    CAPABILITY_SETTINGS, Frame, Manifest, PROTOCOL_VERSION, PluginSettings, SETTINGS_UPDATE,
    SpokenLanguages, TranscriptionOptions, read_frame, reserved_id, write_frame,
};

mod stream;

pub use stream::{StreamEvent, StreamTicket};

/// Mount point of the `com.typewhisper.TypeWhisper.Plugin` extension point.
/// flatpak-builder writes its own `manifest.json` at the root of every
/// extension, so each extension holds its plugin folders one level down.
pub const FLATPAK_EXTENSIONS_DIR: &str = "/app/plugins";

/// Distribution packages install into the first, an administrator's own
/// builds into the second.
pub const SYSTEM_PLUGIN_DIRS: &[&str] = &[
    "/usr/lib/typewhisper/plugins",
    "/usr/local/lib/typewhisper/plugins",
];

/// This build's processor in the manifests' names, `x64` or `arm64`, as in
/// the Windows plugin catalog.
pub const ARCHITECTURE: &str = if cfg!(target_arch = "x86_64") {
    "x64"
} else if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    std::env::consts::ARCH
};

/// Where an installed plugin comes from, which tells who updates and removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A folder in `$TYPEWHISPER_PLUGIN_PATH`.
    Development,
    /// The user's plugin folder, which the in-app catalog fills.
    Catalog,
    /// A Flatpak add-on, `com.typewhisper.TypeWhisper.Plugin.<Name>`.
    AddOn,
    /// A distribution package, or a build the administrator installed under
    /// `/usr/local`.
    Package,
}

impl Origin {
    /// Installed for the whole system rather than by this user.
    pub fn is_system(self) -> bool {
        matches!(self, Origin::AddOn | Origin::Package)
    }
}

/// Why a plugin does not run with this TypeWhisper. Such a plugin is never
/// started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incompatible {
    /// It speaks a newer version of the plugin protocol than this one.
    Protocol(u32),
    /// It needs at least this version of TypeWhisper, its `minHostVersion`.
    HostVersion(String),
    /// It is built only for these processors, in the manifest's names.
    Architecture(Vec<String>),
}

/// The TypeWhisper that runs plugins: its version and its processor.
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    pub version: &'a str,
    /// In the manifests' names, see [`ARCHITECTURE`].
    pub architecture: &'a str,
}

impl<'a> Host<'a> {
    /// This build, with the app's version.
    pub fn this(version: &'a str) -> Self {
        Self {
            version,
            architecture: ARCHITECTURE,
        }
    }

    /// Why the plugin with this manifest cannot run here, if it cannot.
    pub fn incompatibility(&self, manifest: &Manifest) -> Option<Incompatible> {
        if manifest.protocol_version > PROTOCOL_VERSION {
            return Some(Incompatible::Protocol(manifest.protocol_version));
        }
        if compare_versions(&manifest.min_host_version, self.version) == Ordering::Greater {
            return Some(Incompatible::HostVersion(manifest.min_host_version.clone()));
        }
        let runs_here = manifest
            .architectures
            .iter()
            .any(|a| a.eq_ignore_ascii_case(self.architecture));
        (!runs_here).then(|| Incompatible::Architecture(manifest.architectures.clone()))
    }
}

#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub origin: Origin,
    /// Why it cannot run here; `None` for a plugin that can.
    pub incompatible: Option<Incompatible>,
}

impl InstalledPlugin {
    pub fn executable(&self) -> PathBuf {
        self.dir.join(&self.manifest.executable)
    }

    pub fn is_compatible(&self) -> bool {
        self.incompatible.is_none()
    }
}

/// Search folders: development folders first, then the user folder, then system folders.
pub fn plugin_dirs(user_dir: &Path) -> Vec<(PathBuf, Origin)> {
    let mut dirs: Vec<(PathBuf, Origin)> = std::env::var("TYPEWHISPER_PLUGIN_PATH")
        .ok()
        .map(|value| {
            value
                .split(':')
                .filter(|s| !s.is_empty())
                .map(|s| (PathBuf::from(s), Origin::Development))
                .collect()
        })
        .unwrap_or_default();
    dirs.push((user_dir.to_path_buf(), Origin::Catalog));
    dirs.extend(
        subfolders(Path::new(FLATPAK_EXTENSIONS_DIR))
            .into_iter()
            .map(|d| (d, Origin::AddOn)),
    );
    dirs.extend(
        SYSTEM_PLUGIN_DIRS
            .iter()
            .map(|d| (PathBuf::from(d), Origin::Package)),
    );
    dirs
}

/// The folders directly inside `dir`, sorted, or none if it does not exist.
fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    found
}

/// Reads every `*/manifest.json` below the given folders. Plugins that cannot
/// run with `host` are listed too, with the reason.
pub fn discover(dirs: &[(PathBuf, Origin)], host: Host<'_>) -> Vec<InstalledPlugin> {
    let mut found: Vec<InstalledPlugin> = Vec::new();
    for (root, origin) in dirs {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(text) = std::fs::read_to_string(dir.join("manifest.json")) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<Manifest>(&text) else {
                continue;
            };
            // An older protocol than the first is no plugin of ours. An ID the
            // app keeps for itself would share its secrets in the keyring.
            if manifest.protocol_version < PROTOCOL_VERSION
                || !is_inside(&manifest.executable)
                || reserved_id(&manifest.id)
            {
                continue;
            }
            let candidate = InstalledPlugin {
                incompatible: host.incompatibility(&manifest),
                manifest,
                dir,
                origin: *origin,
            };
            match found
                .iter_mut()
                .find(|p| p.manifest.id == candidate.manifest.id)
            {
                Some(existing) if prefer(&candidate, existing) => *existing = candidate,
                Some(_) => {}
                None => found.push(candidate),
            }
        }
    }
    found.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    found
}

/// A relative path that cannot leave the plugin folder.
fn is_inside(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn prefer(candidate: &InstalledPlugin, existing: &InstalledPlugin) -> bool {
    if candidate.is_compatible() != existing.is_compatible() {
        return candidate.is_compatible();
    }
    match compare_versions(&candidate.manifest.version, &existing.manifest.version) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => candidate.origin.is_system() && !existing.origin.is_system(),
    }
}

/// Compares dotted numeric versions; missing or non-numeric parts count as 0.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| {
        v.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        match a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0)) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

#[derive(Debug)]
pub enum PluginError {
    Io(io::Error),
    /// The plugin answered with a JSON-RPC error. `kind` is one of the names in
    /// [`tw_plugin_protocol::error_kind`] when the plugin sent one.
    Plugin {
        code: i64,
        message: String,
        kind: Option<String>,
        /// The service's own words, when the plugin passed them on.
        detail: Option<String>,
    },
    /// The plugin closed its output or sent something that is not a response.
    Protocol(String),
    /// The plugin did not answer in time, so the host stopped it. Names the
    /// request, or `transcription` for [`PluginProcess::transcribe`].
    TimedOut(String),
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PluginError::Io(e) => write!(f, "plugin process: {e}"),
            PluginError::Plugin { message, .. } => write!(f, "{message}"),
            PluginError::Protocol(m) => write!(f, "plugin protocol: {m}"),
            PluginError::TimedOut(m) => write!(f, "plugin timed out during {m} and was stopped"),
        }
    }
}

impl From<io::Error> for PluginError {
    fn from(e: io::Error) -> Self {
        PluginError::Io(e)
    }
}

/// How long a plugin may take before the host stops it. A plugin that hangs
/// would otherwise keep its output open and block the caller for good.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// `initialize`, `transcription.begin` and any request not listed below.
    quick: Duration,
    /// `transcription.loadModel`.
    load_model: Duration,
    /// The longest silence during `models.download`; every notification restarts it.
    download_silence: Duration,
    /// A whole transcription may take this plus `transcribe_per_audio` times the
    /// length of its audio.
    transcribe_base: Duration,
    transcribe_per_audio: u32,
    /// How often the watchdog of a background plugin reads how long the
    /// plugin's threads waited for a CPU, see [`Waiting`].
    wait_check: Duration,
}

impl Limits {
    const DEFAULT: Limits = Limits {
        // Parakeet's `initialize` only checks which model files exist; 30 s leaves room
        // for starting the process from a cold disk on a busy machine.
        quick: Duration::from_secs(30),
        // Parakeet loads its 670 MB model in 1 to 2 s; two minutes also covers a slow
        // disk and a slow CPU.
        load_model: Duration::from_secs(120),
        // Parakeet reports every 1 % (about 5 MB) and stays silent while it unpacks, so
        // ten minutes are enough for a line of about 8 KB/s and a slow unpack.
        download_silence: Duration::from_secs(600),
        // Parakeet decodes 20 to 30 times faster than real time; real time plus 30 s
        // also covers a CPU many times slower and a cold first call.
        transcribe_base: Duration::from_secs(30),
        transcribe_per_audio: 1,
        // A second late at most, against limits of 30 s and more.
        wait_check: Duration::from_secs(1),
    };

    fn of(&self, method: &str) -> Limit {
        match method {
            "transcription.loadModel" => Limit::Total(self.load_model),
            "models.download" => Limit::Silence(self.download_silence),
            _ => Limit::Total(self.quick),
        }
    }

    /// Takes the transcription time a plugin asks for in `initialize`:
    ///
    /// ```json
    /// "transcriptionTimeout": {"baseSeconds": 180, "audioFactor": 3}
    /// ```
    ///
    /// Whisper's large models need many seconds per 30-second window on a CPU.
    /// The limits only grow, and only up to a cap, so that no plugin can switch
    /// the watchdog off.
    fn with_plugin_request(self, info: &Value) -> Limits {
        let requested = &info["transcriptionTimeout"];
        let base = requested["baseSeconds"]
            .as_u64()
            .map_or(self.transcribe_base, Duration::from_secs);
        let per_audio = requested["audioFactor"]
            .as_u64()
            .map_or(self.transcribe_per_audio, |f| f.min(1_000) as u32);
        Limits {
            transcribe_base: base.clamp(self.transcribe_base, MOST_TRANSCRIBE_BASE),
            transcribe_per_audio: per_audio
                .clamp(self.transcribe_per_audio, MOST_TRANSCRIBE_PER_AUDIO),
            ..self
        }
    }

    /// The time for `transcription.begin`, the audio and `transcription.end` together.
    fn transcription(&self, samples: usize) -> Duration {
        let audio = Duration::from_millis(samples as u64 * 1000 / SAMPLE_RATE);
        self.transcribe_base + audio * self.transcribe_per_audio
    }
}

/// Sample rate of the PCM frames the protocol carries.
const SAMPLE_RATE: u64 = 16_000;

/// The longest transcription limits a plugin may ask for.
const MOST_TRANSCRIBE_BASE: Duration = Duration::from_secs(600);
const MOST_TRANSCRIBE_PER_AUDIO: u32 = 10;

/// A call to a background plugin ends at the latest after this many times
/// its limit, however long the plugin's threads waited for a CPU. Otherwise
/// a plugin that loops while other work keeps the cores busy, or that starts
/// more busy threads than there are cores, would never run out of time.
const BACKGROUND_STRETCH: u32 = 10;

/// How long the plugin has before the host gives up on it.
#[derive(Debug, Clone, Copy)]
enum Limit {
    /// Until the response, however many notifications arrive.
    Total(Duration),
    /// Without any message from the plugin, so a long download stays alive while
    /// it reports progress.
    Silence(Duration),
}

impl Limit {
    fn duration(self) -> Duration {
        match self {
            Limit::Total(d) | Limit::Silence(d) => d,
        }
    }
}

/// Reads what the kernel says about each thread of the plugin process, by
/// thread ID, or `None` when the reading fails. [`kernel_waits`] asks the
/// kernel; tests make their own.
type WaitReader = Box<dyn FnMut(u32) -> Option<HashMap<u32, ThreadTimes>> + Send>;

/// What the kernel says about one thread of a plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ThreadTimes {
    /// How long the thread has run so far.
    ran: Duration,
    /// How long it has waited for a CPU so far. The kernel adds a wait when
    /// the thread gets a CPU again.
    waited: Duration,
    /// It runs or waits for a CPU, state `R`, rather than sleeping.
    runnable: bool,
}

impl ThreadTimes {
    /// From the thread's `schedstat`, whose first two fields are the
    /// nanoseconds it ran and waited, and its `stat`, whose third field is
    /// its state.
    fn parse(schedstat: &str, stat: &str) -> Option<Self> {
        let mut times = schedstat.split_whitespace();
        let ran = times.next()?.parse().ok()?;
        let waited = times.next()?.parse().ok()?;
        // The name before the state is in parentheses and may hold any.
        let state = stat[stat.rfind(')')? + 1..].split_whitespace().next()?;
        Some(Self {
            ran: Duration::from_nanos(ran),
            waited: Duration::from_nanos(waited),
            runnable: state == "R",
        })
    }
}

/// The threads of process `pid`, as the kernel counts them.
fn kernel_waits(pid: u32) -> Option<HashMap<u32, ThreadTimes>> {
    thread_times(&Path::new("/proc").join(pid.to_string()).join("task"))
}

/// What the kernel says about each thread under `task_dir`, in the shape
/// of `/proc/<pid>/task`. A reading has every thread or is `None`, as when
/// the kernel does not say.
fn thread_times(task_dir: &Path) -> Option<HashMap<u32, ThreadTimes>> {
    let mut threads = HashMap::new();
    for thread in std::fs::read_dir(task_dir).ok()? {
        let thread = thread.ok()?;
        let Some(id) = thread
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let read = |name| std::fs::read_to_string(thread.path().join(name));
        let (schedstat, stat) = match (read("schedstat"), read("stat")) {
            (Ok(schedstat), Ok(stat)) => (schedstat, stat),
            (Err(error), _) | (_, Err(error)) if ended(&error) => continue,
            _ => return None,
        };
        threads.insert(id, ThreadTimes::parse(&schedstat, &stat)?);
    }
    (!threads.is_empty()).then_some(threads)
}

/// Says that a thread ended between listing it and reading its file.
fn ended(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// Lets the process run at nice 19. Linux keeps the nice value per thread,
/// and the threads a plugin starts for its engine inherit it.
fn lowest_priority(command: &mut Command) {
    // SAFETY: the closure runs in the child between fork and exec and only
    // calls setpriority, which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            // Lowering its own priority is always allowed. Should it fail
            // anyway, the plugin runs at the normal priority.
            libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            Ok(())
        });
    }
}

/// A running plugin. Calls block, so use it from a worker thread.
pub struct PluginProcess {
    child: Arc<Mutex<Child>>,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
    next_id: u64,
    /// The stream that is open, by the ticket `begin_stream` gave for it.
    /// Another stream or transcription closes it, as the plugin then drops it.
    stream: Option<stream::OpenStream>,
    limits: Limits,
    watchdog: Watchdog,
    /// The `capabilities` the plugin returned from `initialize`.
    capabilities: Vec<String>,
    /// What the plugin said in `initialize` about spoken languages.
    spoken_languages: SpokenLanguages,
}

impl PluginProcess {
    /// Starts the plugin and performs `initialize`. Returns the process and the
    /// plugin's answer (capabilities, models).
    pub fn start(
        plugin: &InstalledPlugin,
        data_dir: &Path,
        host_version: &str,
    ) -> Result<(Self, Value), PluginError> {
        Self::start_with(plugin, data_dir, host_version, Limits::DEFAULT, None)
    }

    /// Starts the plugin like [`Self::start`], at the lowest CPU priority
    /// (nice 19), for work that runs next to a dictation, such as File
    /// Transcription. Two local engines that each use every core at the same
    /// priority slow each other down many times over; this way the dictation
    /// takes the cores while it runs, and the background work the rest.
    ///
    /// The time the plugin's threads wait for a CPU meanwhile does not count
    /// against its limits, see [`Waiting`].
    pub fn start_in_background(
        plugin: &InstalledPlugin,
        data_dir: &Path,
        host_version: &str,
    ) -> Result<(Self, Value), PluginError> {
        let waits: WaitReader = Box::new(kernel_waits);
        Self::start_with(plugin, data_dir, host_version, Limits::DEFAULT, Some(waits))
    }

    /// Starts the plugin in the background when `background` reads its
    /// threads' waits.
    fn start_with(
        plugin: &InstalledPlugin,
        data_dir: &Path,
        host_version: &str,
        limits: Limits,
        background: Option<WaitReader>,
    ) -> Result<(Self, Value), PluginError> {
        if !plugin.is_compatible() {
            return Err(PluginError::Protocol(
                "the plugin does not run with this version of TypeWhisper".into(),
            ));
        }
        // Its models and files are the user's alone.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(data_dir)?;
        // A relative program path would be resolved after the change of directory.
        let executable = std::path::absolute(plugin.executable())?;
        let mut command = Command::new(executable);
        command
            .current_dir(&plugin.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if background.is_some() {
            lowest_priority(&mut command);
        }
        let mut child = command.spawn()?;
        let input = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let waiting = background.map(|read| Waiting::new(read, child.id(), limits.wait_check));
        let child = Arc::new(Mutex::new(child));
        let watchdog = match Watchdog::start(Arc::clone(&child), waiting) {
            Ok(watchdog) => watchdog,
            Err(e) => {
                // No process owns the plugin yet, so nothing else would reap it.
                let mut child = lock(&child);
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
        };
        let mut process = Self {
            child,
            input,
            output,
            next_id: 0,
            stream: None,
            limits,
            watchdog,
            capabilities: Vec::new(),
            spoken_languages: SpokenLanguages::default(),
        };
        let info = process.call(
            "initialize",
            json!({"protocolVersion": PROTOCOL_VERSION, "hostVersion": host_version, "dataDir": data_dir}),
            &mut |_, _| {},
        )?;
        process.limits = limits.with_plugin_request(&info);
        process.capabilities = info["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        process.spoken_languages = SpokenLanguages::from_json(&info);
        Ok((process, info))
    }

    /// What the plugin does with spoken languages, as it said in `initialize`.
    /// Its models may narrow it, see [`SpokenLanguages::for_model`].
    pub fn spoken_languages(&self) -> &SpokenLanguages {
        &self.spoken_languages
    }

    /// Stops the plugin from another thread, such as when the user cancels a
    /// long transcription. The protocol has no request for that.
    pub fn stopper(&self) -> Stopper {
        Stopper(Arc::clone(&self.child))
    }

    /// Whether the plugin's process has ended, as when it crashed or was
    /// killed. Its calls fail from then on.
    pub fn has_exited(&self) -> bool {
        matches!(lock(&self.child).try_wait(), Ok(Some(_)))
    }

    /// True when the plugin takes [`PluginSettings`].
    pub fn takes_settings(&self) -> bool {
        self.capabilities.iter().any(|c| c == CAPABILITY_SETTINGS)
    }

    /// Gives the plugin its settings, replacing the ones it had. Returns the
    /// plugin's answer, or `Null` without asking a plugin that takes no settings.
    pub fn configure(&mut self, settings: &PluginSettings) -> Result<Value, PluginError> {
        if !self.takes_settings() {
            return Ok(Value::Null);
        }
        let params = serde_json::to_value(settings).map_err(io::Error::from)?;
        self.call(SETTINGS_UPDATE, params, &mut |_, _| {})
    }

    /// Sends a request and waits for its response. Notifications that arrive in
    /// between (for example download progress) go to `on_notification`.
    ///
    /// A plugin that does not answer in time is stopped, and the call returns
    /// [`PluginError::TimedOut`]. The process cannot be used after that.
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        on_notification: &mut dyn FnMut(&str, &Value),
    ) -> Result<Value, PluginError> {
        let limit = self.limits.of(method);
        self.within(method, limit, |process| {
            process.request(method, params, limit, on_notification)
        })
    }

    /// Like [`Self::call`], with a limit the caller sets, for requests whose
    /// time depends on a setting, such as a language model's request timeout.
    pub fn call_with_limit(
        &mut self,
        method: &str,
        params: Value,
        limit: Duration,
        on_notification: &mut dyn FnMut(&str, &Value),
    ) -> Result<Value, PluginError> {
        let limit = Limit::Total(limit);
        self.within(method, limit, |process| {
            process.request(method, params, limit, on_notification)
        })
    }

    /// Transcribes 16 kHz mono audio with the loaded model.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
    ) -> Result<Value, PluginError> {
        let options = TranscriptionOptions {
            language: language.map(str::to_owned),
            ..TranscriptionOptions::default()
        };
        self.transcribe_with(samples, &options)
    }

    /// Transcribes like [`Self::transcribe`] with the spoken language, the
    /// language hints, the translation and the prompt in `options`. The caller
    /// gives a plugin only those it said it takes.
    pub fn transcribe_with(
        &mut self,
        samples: &[f32],
        options: &TranscriptionOptions,
    ) -> Result<Value, PluginError> {
        let limit = Limit::Total(self.limits.transcription(samples.len()));
        let mut begin = serde_json::to_value(options).map_err(io::Error::from)?;
        begin["requestId"] = json!("dictation");
        // The plugin drops an open stream for this request.
        self.stream = None;
        self.within("transcription", limit, |process| {
            process.request("transcription.begin", begin, limit, &mut |_, _| {})?;
            for chunk in samples.chunks(1600) {
                write_frame(&mut process.input, &Frame::Pcm(chunk.to_vec()))?;
            }
            process.request(
                "transcription.end",
                json!({"requestId": "dictation"}),
                limit,
                &mut |_, _| {},
            )
        })
    }

    /// Runs `work` under the watchdog. If the limit runs out, the watchdog kills
    /// the plugin, which ends any read or write that `work` is blocked in.
    fn within<T>(
        &mut self,
        what: &str,
        limit: Limit,
        work: impl FnOnce(&mut Self) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        self.watchdog.arm(limit.duration());
        let result = work(self);
        self.watchdog.disarm();
        if self.watchdog.fired() {
            return Err(PluginError::TimedOut(what.to_owned()));
        }
        result
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        limit: Limit,
        on_notification: &mut dyn FnMut(&str, &Value),
    ) -> Result<Value, PluginError> {
        self.next_id += 1;
        let id = self.next_id;
        write_frame(
            &mut self.input,
            &Frame::Json(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})),
        )?;
        loop {
            match read_frame(&mut self.output)? {
                None => {
                    return Err(PluginError::Protocol(format!(
                        "plugin exited during {method}"
                    )));
                }
                Some(Frame::Pcm(_)) => {
                    return Err(PluginError::Protocol("unexpected audio from plugin".into()));
                }
                Some(Frame::Json(message)) => {
                    if message.get("id").and_then(Value::as_u64) == Some(id) {
                        // Some JSON-RPC libraries write the error they do not have
                        // as null.
                        let error = message.get("error").filter(|error| !error.is_null());
                        if let Some(error) = error {
                            return Err(PluginError::Plugin {
                                code: error["code"].as_i64().unwrap_or(0),
                                message: error["message"]
                                    .as_str()
                                    .unwrap_or("plugin error")
                                    .to_owned(),
                                kind: error["data"]["kind"].as_str().map(str::to_owned),
                                detail: error["data"]["detail"].as_str().map(str::to_owned),
                            });
                        }
                        return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                    }
                    if let Some(name) = message.get("method").and_then(Value::as_str) {
                        if let Limit::Silence(silence) = limit {
                            self.watchdog.arm(silence);
                        }
                        on_notification(name, message.get("params").unwrap_or(&Value::Null));
                    }
                }
            }
        }
    }
}

/// Ends a plugin process from outside the thread that calls it, see
/// [`PluginProcess::stopper`]. The call that waits for the plugin returns an
/// error, and the process cannot be used after that.
#[derive(Clone)]
pub struct Stopper(Arc<Mutex<Child>>);

impl Stopper {
    pub fn stop(&self) {
        // The pipes close with the process, so a blocked read or write returns.
        let _ = lock(&self.0).kill();
    }
}

/// How long the plugin gets to exit after `shutdown`.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

impl Drop for PluginProcess {
    fn drop(&mut self) {
        // A plugin that no longer reads its input would block this write; the
        // watchdog ends it.
        self.watchdog.arm(SHUTDOWN_GRACE);
        let _ = write_frame(
            &mut self.input,
            &Frame::Json(json!({"jsonrpc": "2.0", "id": 0, "method": "shutdown"})),
        );
        // Give the plugin a moment to exit on its own, then make sure it is gone.
        let mut child = lock(&self.child);
        for _ in 0..20 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(SHUTDOWN_GRACE / 20);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// One thread per plugin process that kills the plugin when a deadline passes.
/// Calls move the deadline; the thread sleeps until it is due. For a plugin
/// in the background it also wakes to move the deadline by the time the
/// plugin waited for a CPU, see [`Waiting`].
struct Watchdog {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<WatchState>,
    changed: Condvar,
}

#[derive(Default)]
struct WatchState {
    armed: Option<Armed>,
    /// Counts the calls to `arm`.
    arms: u64,
    /// The watchdog killed the plugin. It stays set, as the process is gone.
    fired: bool,
    stop: bool,
}

/// The limit of the call that runs.
#[derive(Debug, Clone, Copy)]
struct Armed {
    limit: Duration,
    /// The plugin is killed once this passes.
    deadline: Instant,
    /// How far the time a background plugin waited for a CPU can move the
    /// deadline, see [`BACKGROUND_STRETCH`].
    latest: Instant,
    /// The call to `arm` that set this limit.
    arm: u64,
}

impl Watchdog {
    fn start(child: Arc<Mutex<Child>>, waiting: Option<Waiting>) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let thread = std::thread::Builder::new()
            .name("plugin-watchdog".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || watch(&shared, &child, waiting)
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Kills the plugin unless `disarm` or another `arm` comes within `limit`.
    fn arm(&self, limit: Duration) {
        let now = Instant::now();
        let deadline = now + limit;
        let latest = now
            .checked_add(limit.saturating_mul(BACKGROUND_STRETCH))
            .unwrap_or(deadline);
        let mut state = lock(&self.shared.state);
        state.arms += 1;
        state.armed = Some(Armed {
            limit,
            deadline,
            latest,
            arm: state.arms,
        });
        drop(state);
        self.shared.changed.notify_one();
    }

    fn disarm(&self) {
        lock(&self.shared.state).armed = None;
    }

    fn fired(&self) -> bool {
        lock(&self.shared.state).fired
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.changed.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(shared: &Shared, child: &Mutex<Child>, mut waiting: Option<Waiting>) {
    let mut state = lock(&shared.state);
    while !state.stop {
        let Some(mut armed) = state.armed else {
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let now = Instant::now();
        let due = match &mut waiting {
            Some(waiting) => {
                let due = waiting.check(&mut armed, now);
                state.armed = Some(armed);
                due
            }
            None => armed.deadline,
        };
        if now < due {
            state = shared
                .changed
                .wait_timeout(state, due - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            continue;
        }
        state.armed = None;
        state.fired = true;
        drop(state);
        // The pipes close with the process, so the blocked read or write returns.
        let _ = lock(child).kill();
        state = lock(&shared.state);
    }
}

/// The time a background plugin's threads waited for a CPU, which does not
/// count against its limit. At nice 19 the plugin gets little CPU time while
/// work at normal priority keeps the cores busy, and a transcription that
/// finishes in time on idle cores can take many times as long.
///
/// The watchdog reads each thread's total wait from the kernel every
/// [`Limits::wait_check`] and moves the deadline by the longest wait of one
/// thread since the reading before: an engine's threads wait for each other,
/// so the one that waits longest holds back the work. The kernel adds a wait
/// to the total only when the thread gets a CPU again, at nice 19 next to a
/// busy thread about every 200 ms, so a reading can bring in waiting from
/// before the one before, or from before the call. The plugin therefore never
/// has more than its full limit left. For the same reason a thread that
/// waits right now is not counted yet: when the deadline passes while a
/// thread is ready to run, the plugin gets one more reading, and more for as
/// long as such a thread has neither run nor been counted waiting since the
/// reading before, as it waits for a CPU all along.
///
/// A plugin that sleeps, blocks or deadlocks does not wait for a CPU and has
/// no thread ready to run, so it runs out of time as before. One that loops
/// on cores that nothing else needs hardly waits and runs at each reading, so
/// it is stopped one reading after its deadline. The deadline moves to [`Armed::latest`] at most.
///
/// Where the kernel does not count the waits, the limits run in wall time: a
/// kernel without `CONFIG_SCHED_INFO` has no `schedstat`, and one before 5.14
/// without schedstats or delay accounting writes zeros. Distribution kernels
/// count them.
struct Waiting {
    read: WaitReader,
    pid: u32,
    every: Duration,
    /// When the waits were read last, during which call to `arm`.
    read_at: Option<(Instant, u64)>,
    /// The threads at the last reading of the call that worked.
    last: Option<HashMap<u32, ThreadTimes>>,
    /// The deadline had passed at the last reading, and the plugin got one
    /// more.
    overdue: bool,
}

impl Waiting {
    fn new(read: WaitReader, pid: u32, every: Duration) -> Self {
        Self {
            read,
            pid,
            every,
            read_at: None,
            last: None,
            overdue: false,
        }
    }

    /// Reads the waits if it is time and moves the deadline by them. Returns
    /// when the watchdog looks again, or `now` when the plugin's time is up.
    /// The watchdog stops the plugin right after a reading, so that the latest
    /// wait counts first, or at [`Armed::latest`] without one.
    fn check(&mut self, armed: &mut Armed, now: Instant) -> Instant {
        if now >= armed.latest {
            return now;
        }
        match self.read_at {
            Some((at, arm)) if arm == armed.arm => {
                let next = (at + self.every).min(armed.latest);
                if now < next {
                    return next;
                }
            }
            // A new call's time starts now.
            _ => {
                self.last = None;
                self.overdue = false;
            }
        }
        let mut runnable = false;
        // A thread ready to run that has not run since the last reading.
        let mut queued = false;
        // A reading that fails says nothing. The next one counts from the last
        // that worked, so that no wait counts twice. Nor does a reading of
        // zeros from a kernel that does not count: a looping thread would
        // look queued at every reading.
        let counted = |threads: &HashMap<u32, ThreadTimes>| {
            threads
                .values()
                .any(|thread| !thread.ran.is_zero() || !thread.waited.is_zero())
        };
        if let Some(threads) = (self.read)(self.pid).filter(counted) {
            if let Some(last) = &self.last {
                // A thread started since the last reading has waited only since then.
                let longest = threads
                    .iter()
                    .map(|(id, thread)| {
                        let before = last.get(id).copied().unwrap_or_default();
                        thread.waited.saturating_sub(before.waited)
                    })
                    .max()
                    .unwrap_or_default();
                armed.deadline = (armed.deadline + longest)
                    .min(now + armed.limit)
                    .min(armed.latest);
                queued = threads.iter().any(|(id, thread)| {
                    thread.runnable
                        && last.get(id).is_some_and(|before| {
                            before.ran == thread.ran && before.waited == thread.waited
                        })
                });
            }
            runnable = threads.values().any(|thread| thread.runnable);
            self.last = Some(threads);
        }
        self.read_at = Some((now, armed.arm));
        let next = (now + self.every).min(armed.latest);
        if now < armed.deadline {
            self.overdue = false;
            return next;
        }
        if (runnable && !self.overdue) || queued {
            self.overdue = true;
            return next;
        }
        now
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(root: &Path, folder: &str, version: &str, executable: &str) {
        write_manifest(
            root,
            folder,
            json!({
                "id": "com.typewhisper.example", "name": "Example", "version": version, "protocolVersion": 1,
                "minHostVersion": "0.1.0", "executable": executable, "categories": ["transcription"],
                "locality": "local", "architectures": ["x64", "arm64"]
            }),
        );
    }

    fn write_manifest(root: &Path, folder: &str, manifest: Value) {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("tw-plugin-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    /// Version 1.2.0 on an ARM computer.
    const HOST: Host<'static> = Host {
        version: "1.2.0",
        architecture: "arm64",
    };

    #[test]
    fn highest_version_wins_and_system_wins_ties() {
        let root = temp_root("versions");
        let (user, system) = (root.join("user"), root.join("system"));
        write_plugin(&user, "a", "1.10.0", "bin/example");
        write_plugin(&system, "a", "1.9.3", "bin/example");
        let dirs = [(user, Origin::Catalog), (system.clone(), Origin::Package)];
        let found = discover(&dirs, HOST);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].manifest.version, "1.10.0");
        assert_eq!(found[0].origin, Origin::Catalog);

        write_plugin(&system, "a", "1.10.0", "bin/example");
        let found = discover(&dirs, HOST);
        assert_eq!(found[0].origin, Origin::Package);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_executables_outside_the_plugin_folder() {
        let root = temp_root("paths");
        write_plugin(&root, "a", "1.0.0", "../../bin/sh");
        write_plugin(&root, "b", "1.0.0", "/bin/sh");
        assert!(discover(&[(root.clone(), Origin::Catalog)], HOST).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_a_plugin_with_an_id_the_app_keeps_for_itself() {
        let root = temp_root("reserved");
        for (folder, id) in [
            ("license", "com.typewhisper.license"),
            ("below", "com.typewhisper.license.keys"),
            ("example", "com.typewhisper.example"),
        ] {
            write_manifest(
                &root,
                folder,
                json!({
                    "id": id, "name": "Example", "version": "1.0.0", "protocolVersion": 1,
                    "minHostVersion": "0.1.0", "executable": "bin/example",
                    "categories": ["transcription"], "locality": "cloud",
                    "architectures": ["x64", "arm64"]
                }),
            );
        }
        let found = discover(&[(root.clone(), Origin::Catalog)], HOST);
        let ids: Vec<_> = found.iter().map(|p| p.manifest.id.as_str()).collect();
        assert_eq!(ids, ["com.typewhisper.example"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn finds_plugins_inside_flatpak_extensions() {
        let root = temp_root("extensions");
        let extension = root.join("Parakeet");
        write_plugin(
            &extension,
            "com.typewhisper.example",
            "1.0.0",
            "bin/example",
        );
        // flatpak-builder's own manifest at the extension root is no plugin.
        std::fs::write(extension.join("manifest.json"), r#"{"id": "x"}"#).unwrap();
        std::fs::write(root.join("stray-file"), "").unwrap();

        let roots = subfolders(&root);
        assert_eq!(roots, std::slice::from_ref(&extension));
        let found = discover(&[(extension, Origin::AddOn)], HOST);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].manifest.id, "com.typewhisper.example");
        assert_eq!(found[0].origin, Origin::AddOn);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn names_where_each_folder_comes_from() {
        let dirs = plugin_dirs(Path::new("/home/user/.local/share/typewhisper/plugins"));
        let origin = |dir: &str| dirs.iter().find(|(d, _)| d == Path::new(dir)).map(|d| d.1);
        assert_eq!(
            origin("/home/user/.local/share/typewhisper/plugins"),
            Some(Origin::Catalog)
        );
        assert_eq!(
            origin("/usr/lib/typewhisper/plugins"),
            Some(Origin::Package)
        );
        assert!(Origin::Package.is_system() && Origin::AddOn.is_system());
        assert!(!Origin::Catalog.is_system() && !Origin::Development.is_system());
    }

    #[test]
    fn says_why_a_plugin_cannot_run_here() {
        let manifest = |protocol: u32, min_host: &str, architectures: Value| -> Manifest {
            serde_json::from_value(json!({
                "id": "com.typewhisper.example", "name": "Example", "version": "1.0.0",
                "protocolVersion": protocol, "minHostVersion": min_host, "executable": "bin/example",
                "categories": ["transcription"], "locality": "local", "architectures": architectures
            }))
            .unwrap()
        };
        let both = json!(["x64", "arm64"]);
        assert_eq!(
            HOST.incompatibility(&manifest(1, "1.2", both.clone())),
            None
        );
        assert_eq!(
            HOST.incompatibility(&manifest(1, "1.10.0", both.clone())),
            Some(Incompatible::HostVersion("1.10.0".into()))
        );
        assert_eq!(
            HOST.incompatibility(&manifest(2, "0.1.0", both)),
            Some(Incompatible::Protocol(2))
        );
        assert_eq!(
            HOST.incompatibility(&manifest(1, "0.1.0", json!(["x64"]))),
            Some(Incompatible::Architecture(vec!["x64".into()]))
        );
        assert_eq!(
            HOST.incompatibility(&manifest(1, "0.1.0", json!([]))),
            Some(Incompatible::Architecture(vec![]))
        );
        // As the Windows catalog compares them.
        assert_eq!(
            HOST.incompatibility(&manifest(1, "0.1.0", json!(["ARM64"]))),
            None
        );
    }

    #[test]
    fn lists_a_plugin_that_cannot_run_and_prefers_one_that_can() {
        let root = temp_root("compatibility");
        let (user, system) = (root.join("user"), root.join("system"));
        let manifest = |version: &str, min_host: &str| {
            json!({
                "id": "com.typewhisper.example", "name": "Example", "version": version,
                "protocolVersion": 1, "minHostVersion": min_host, "executable": "bin/example",
                "categories": ["transcription"], "locality": "local", "architectures": ["arm64"]
            })
        };
        // A newer copy that needs a newer TypeWhisper.
        write_manifest(&user, "a", manifest("2.0.0", "9.0.0"));
        let found = discover(&[(user.clone(), Origin::Catalog)], HOST);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].incompatible,
            Some(Incompatible::HostVersion("9.0.0".into()))
        );

        write_manifest(&system, "a", manifest("1.0.0", "1.0.0"));
        let found = discover(
            &[(user.clone(), Origin::Catalog), (system, Origin::Package)],
            HOST,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].manifest.version, "1.0.0");
        assert!(found[0].is_compatible());

        // A plugin of an older protocol than the first is none of ours.
        let mut old = manifest("1.0.0", "1.0.0");
        old["protocolVersion"] = json!(0);
        write_manifest(&user, "a", old);
        assert!(discover(&[(user, Origin::Catalog)], HOST).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn does_not_start_a_plugin_that_cannot_run_here() {
        let root = temp_root("refuse");
        let mut plugin = fake_plugin(&root, "touch started", &[]);
        plugin.incompatible = Some(Incompatible::HostVersion("9.0.0".into()));
        let result = PluginProcess::start(&plugin, &root.join("data"), "1.0.0");
        assert!(matches!(result, Err(PluginError::Protocol(_))));
        assert!(!root.join("fake/started").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn runs_a_background_plugin_at_the_lowest_priority() {
        let root = temp_root("background");
        let plugin = fake_plugin(
            &root,
            "nice > niceness\ncat initialize.frame\nexec cat > /dev/null",
            &[("initialize.frame", response(1, json!({"models": []})))],
        );
        let (process, _) = start_fake_with(&plugin, &root, FAST, &kernel).unwrap();
        let niceness = std::fs::read_to_string(root.join("fake/niceness")).unwrap();
        assert_eq!(niceness.trim(), "19");
        drop(process);

        std::fs::remove_file(root.join("fake/niceness")).unwrap();
        let (process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let niceness = std::fs::read_to_string(root.join("fake/niceness")).unwrap();
        // SAFETY: getpriority has no preconditions.
        let own = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert_eq!(niceness.trim(), own.to_string());
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn compares_versions_numerically() {
        assert_eq!(compare_versions("1.10.0", "1.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Equal);
    }

    /// Short limits for the fake plugins. `quick` still leaves them time to start
    /// on a busy machine.
    const FAST: Limits = Limits {
        quick: Duration::from_secs(2),
        load_model: Duration::from_millis(300),
        download_silence: Duration::from_secs(1),
        transcribe_base: Duration::from_millis(300),
        transcribe_per_audio: 0,
        wait_check: Duration::from_millis(50),
    };

    /// Longer than any test waits, so a plugin still sleeping proves that the
    /// watchdog ended it.
    const HANG: &str = "exec sleep 30";

    fn frame(message: Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &Frame::Json(message)).unwrap();
        bytes
    }

    fn response(id: u64, result: Value) -> Vec<u8> {
        frame(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    /// A plugin made of a shell script. It runs in its own folder, where it can
    /// `cat` the given frames to answer requests.
    fn fake_plugin(root: &Path, script: &str, frames: &[(&str, Vec<u8>)]) -> InstalledPlugin {
        use std::os::unix::fs::PermissionsExt;
        write_plugin(root, "fake", "1.0.0", "plugin");
        let dir = root.join("fake");
        for (name, bytes) in frames {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let executable = dir.join("plugin");
        std::fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        discover(
            &[(root.to_path_buf(), Origin::Catalog)],
            Host::this("0.1.0"),
        )
        .remove(0)
    }

    /// Starts a fake plugin. While one test writes its script, another may be
    /// starting a process that briefly inherits the open file, and exec then
    /// fails with "Text file busy". Trying again a moment later works.
    fn start_fake(
        plugin: &InstalledPlugin,
        root: &Path,
        limits: Limits,
    ) -> Result<(PluginProcess, Value), PluginError> {
        start_fake_with(plugin, root, limits, &|| None)
    }

    /// Starts a fake plugin in the background when `background` gives a
    /// reader of its waits.
    fn start_fake_with(
        plugin: &InstalledPlugin,
        root: &Path,
        limits: Limits,
        background: &dyn Fn() -> Option<WaitReader>,
    ) -> Result<(PluginProcess, Value), PluginError> {
        for _ in 0..50 {
            match PluginProcess::start_with(
                plugin,
                &root.join("data"),
                "0.1.0",
                limits,
                background(),
            ) {
                Err(PluginError::Io(e)) if e.kind() == io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                started => return started,
            }
        }
        panic!("the fake plugin stayed busy");
    }

    fn killed(process: &PluginProcess) -> bool {
        use std::os::unix::process::ExitStatusExt;
        lock(&process.child).wait().unwrap().signal() == Some(9)
    }

    #[test]
    fn leaves_an_answering_plugin_alone() {
        let root = temp_root("answering");
        let plugin = fake_plugin(
            &root,
            // The download takes longer than its silence limit but reports progress
            // in between.
            "cat initialize.frame\n\
             for i in 1 2 3 4 5 6; do sleep 0.3; cat progress.frame; done\n\
             cat download.frame begin.frame end.frame\n\
             exec cat > /dev/null",
            &[
                ("initialize.frame", response(1, json!({"models": []}))),
                (
                    "progress.frame",
                    frame(json!({"jsonrpc": "2.0", "method": "models.progress"})),
                ),
                ("download.frame", response(2, json!({"installed": true}))),
                ("begin.frame", response(3, json!({}))),
                ("end.frame", response(4, json!({"text": "hello"}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();

        let mut progress = 0;
        let started = Instant::now();
        let downloaded = process.call("models.download", json!({}), &mut |method, _| {
            assert_eq!(method, "models.progress");
            progress += 1;
        });
        assert_eq!(downloaded.unwrap(), json!({"installed": true}));
        assert_eq!(progress, 6);
        assert!(started.elapsed() > FAST.download_silence);

        let transcribed = process.transcribe(&[0.0; 16_000], None).unwrap();
        assert_eq!(transcribed["text"], "hello");
        assert!(lock(&process.child).try_wait().unwrap().is_none());
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_the_user_can_read_the_plugins_data() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("data-mode");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame\nexec cat > /dev/null",
            &[("initialize.frame", response(1, json!({"models": []})))],
        );
        let (process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let mode = std::fs::metadata(root.join("data"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn takes_a_null_error_as_success() {
        let root = temp_root("null-error");
        let answer = |id: u64, result: Value| {
            frame(json!({"jsonrpc": "2.0", "id": id, "result": result, "error": null}))
        };
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame answer.frame\nexec cat > /dev/null",
            &[
                ("initialize.frame", answer(1, json!({"models": []}))),
                ("answer.frame", answer(2, json!({"text": "done"}))),
            ],
        );
        let (mut process, info) = start_fake(&plugin, &root, FAST).unwrap();
        assert_eq!(info, json!({"models": []}));

        let answered = process.call("llm.process", json!({}), &mut |_, _| {});
        assert_eq!(answered.unwrap(), json!({"text": "done"}));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_plugin_that_does_not_answer() {
        let root = temp_root("silent");
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame\n{HANG}"),
            &[("initialize.frame", response(1, json!({})))],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();

        let started = Instant::now();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert!(matches!(loaded, Err(PluginError::TimedOut(m)) if m == "transcription.loadModel"));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(killed(&process));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn another_thread_can_stop_a_plugin_that_transcribes() {
        let root = temp_root("stopper");
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame begin.frame\n{HANG}"),
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
            ],
        );
        let patient = Limits {
            transcribe_base: Duration::from_secs(10),
            ..FAST
        };
        let (mut process, _) = start_fake(&plugin, &root, patient).unwrap();
        assert!(!process.has_exited());
        let stopper = process.stopper();
        let stopping = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stopper.stop();
        });
        let started = Instant::now();
        let transcribed = process.transcribe(&[0.0; 16_000], None);
        stopping.join().unwrap();
        // Not the watchdog: the stopper ended it long before the limit. The
        // audio or the wait for the answer breaks off, whichever ran.
        assert!(matches!(
            transcribed,
            Err(PluginError::Protocol(_) | PluginError::Io(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(killed(&process));
        assert!(process.has_exited());
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_call_with_its_own_limit_waits_that_long() {
        let root = temp_root("own-limit");
        // The answer comes after the quick limit, but within the caller's.
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame\nsleep 2.5\ncat answer.frame\n{HANG}"),
            &[
                ("initialize.frame", response(1, json!({}))),
                ("answer.frame", response(2, json!({"text": "done"}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let answered = process.call_with_limit(
            "llm.process",
            json!({}),
            Duration::from_secs(8),
            &mut |_, _| {},
        );
        assert_eq!(answered.unwrap(), json!({"text": "done"}));

        let stopped = process.call_with_limit(
            "llm.process",
            json!({}),
            Duration::from_millis(300),
            &mut |_, _| {},
        );
        assert!(
            matches!(&stopped, Err(PluginError::TimedOut(m)) if m == "llm.process"),
            "{stopped:?}"
        );
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_plugin_that_hangs_on_start() {
        let root = temp_root("hanging-start");
        let plugin = fake_plugin(&root, &format!("echo $$ > pid\n{HANG}"), &[]);
        let limits = Limits {
            quick: Duration::from_millis(500),
            ..FAST
        };

        let started = Instant::now();
        let result = start_fake(&plugin, &root, limits);
        assert!(matches!(result, Err(PluginError::TimedOut(m)) if m == "initialize"));
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(plugin.dir.join("pid")).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_plugin_that_stops_reading_audio() {
        let root = temp_root("deaf");
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame begin.frame\n{HANG}"),
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();

        // Five seconds of audio overfill the pipe, so the host blocks while writing it.
        let started = Instant::now();
        let transcribed = process.transcribe(&[0.0; 5 * 16_000], None);
        assert!(matches!(transcribed, Err(PluginError::TimedOut(m)) if m == "transcription"));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(killed(&process));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The frames the host wrote to a fake plugin that saved its input to `input`.
    fn requests(plugin: &InstalledPlugin) -> Vec<Value> {
        let bytes = std::fs::read(plugin.dir.join("input")).unwrap();
        let mut reader = bytes.as_slice();
        let mut found = Vec::new();
        while let Ok(Some(frame)) = read_frame(&mut reader) {
            if let Frame::Json(message) = frame {
                found.push(message);
            }
        }
        found
    }

    #[test]
    fn gives_settings_only_to_a_plugin_that_takes_them() {
        let root = temp_root("settings");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame settings.frame failure.frame\nexec cat > input",
            &[
                (
                    "initialize.frame",
                    response(1, json!({"capabilities": ["transcription", "settings"]})),
                ),
                ("settings.frame", response(2, json!({"configured": true}))),
                (
                    "failure.frame",
                    frame(json!({"jsonrpc": "2.0", "id": 3, "error": {
                        "code": -32020, "message": "Invalid API key",
                        "data": {"kind": "authentication"}
                    }})),
                ),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        assert!(process.takes_settings());
        let settings: PluginSettings = serde_json::from_value(json!({
            "values": {"selectedModel": "whisper-large-v3"}, "secrets": {"api-key": "gsk_test"}
        }))
        .unwrap();
        assert_eq!(
            process.configure(&settings).unwrap(),
            json!({"configured": true})
        );
        let options = TranscriptionOptions {
            language: Some("de".into()),
            prompt: Some("TypeWhisper".into()),
            ..TranscriptionOptions::default()
        };
        let failed = process.transcribe_with(&[0.0; 1600], &options);
        assert!(matches!(
            failed,
            Err(PluginError::Plugin { code: -32020, kind: Some(k), .. }) if k == "authentication"
        ));
        drop(process);

        let sent = requests(&plugin);
        assert_eq!(sent[1]["method"], SETTINGS_UPDATE);
        assert_eq!(sent[1]["params"]["secrets"]["api-key"], "gsk_test");
        assert_eq!(
            sent[1]["params"]["values"]["selectedModel"],
            "whisper-large-v3"
        );
        assert_eq!(sent[2]["method"], "transcription.begin");
        assert_eq!(sent[2]["params"]["language"], "de");
        assert_eq!(sent[2]["params"]["prompt"], "TypeWhisper");
        assert_eq!(sent[2]["params"]["requestId"], "dictation");
        // Nothing the plugin did not ask for.
        assert!(sent[2]["params"].get("languageHints").is_none());
        assert!(sent[2]["params"].get("translate").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sends_language_hints_and_translation() {
        let root = temp_root("hints");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame end.frame\nexec cat > input",
            &[
                (
                    "initialize.frame",
                    response(
                        1,
                        json!({"supportedLanguages": ["de", "en"], "acceptsLanguageHints": true}),
                    ),
                ),
                ("begin.frame", response(2, json!({}))),
                ("end.frame", response(3, json!({"text": "Hello"}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let languages = process.spoken_languages();
        assert!(languages.accepts_language_hints && !languages.supports_translation);
        assert_eq!(
            languages.supported_languages.as_deref(),
            Some(&["de".to_owned(), "en".to_owned()][..])
        );
        let options = TranscriptionOptions {
            language_hints: vec!["de".into(), "en".into()],
            translate: true,
            ..TranscriptionOptions::default()
        };
        let transcribed = process.transcribe_with(&[0.0; 1600], &options).unwrap();
        assert_eq!(transcribed["text"], "Hello");
        drop(process);

        let begin = &requests(&plugin)[1];
        assert_eq!(begin["method"], "transcription.begin");
        assert_eq!(
            begin["params"],
            json!({"requestId": "dictation", "language": null,
                   "languageHints": ["de", "en"], "translate": true})
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn keeps_settings_from_a_plugin_without_the_capability() {
        let root = temp_root("no-settings");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame\nexec cat > input",
            &[(
                "initialize.frame",
                response(1, json!({"capabilities": ["transcription"]})),
            )],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        assert!(!process.takes_settings());
        let mut settings = PluginSettings::default();
        settings.secrets.insert("api-key".into(), "gsk_test".into());
        assert_eq!(process.configure(&settings).unwrap(), Value::Null);
        drop(process);

        let sent = requests(&plugin);
        assert_eq!(sent[0]["method"], "initialize");
        assert!(sent.iter().all(|m| m["method"] != SETTINGS_UPDATE));
        let bytes = std::fs::read(plugin.dir.join("input")).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("gsk_test"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn gives_transcription_time_for_its_audio() {
        let minute = 60 * SAMPLE_RATE as usize;
        assert_eq!(
            Limits::DEFAULT.transcription(minute),
            Duration::from_secs(90)
        );
    }

    #[test]
    fn gives_a_slow_plugin_the_time_it_asks_for_within_bounds() {
        let minute = 60 * SAMPLE_RATE as usize;
        let ask = |base: u64, factor: u64| {
            Limits::DEFAULT
                .with_plugin_request(
                    &json!({"transcriptionTimeout": {"baseSeconds": base, "audioFactor": factor}}),
                )
                .transcription(minute)
        };
        assert_eq!(ask(180, 3), Duration::from_secs(180 + 3 * 60));
        // Never shorter than the default, never longer than the cap.
        assert_eq!(ask(1, 0), Duration::from_secs(90));
        assert_eq!(ask(1_000_000, 1_000), Duration::from_secs(600 + 10 * 60));
        let unchanged = Limits::DEFAULT.with_plugin_request(&json!({"models": []}));
        assert_eq!(unchanged.transcription(minute), Duration::from_secs(90));
        assert_eq!(unchanged.load_model, Limits::DEFAULT.load_model);
    }

    /// The waits as the kernel counts them, as in the app.
    fn kernel() -> Option<WaitReader> {
        Some(Box::new(kernel_waits))
    }

    /// Made-up waits of a plugin whose engine thread waited for a CPU
    /// `share` of the time since the plugin started, next to an idle thread.
    fn waiting(share: f64) -> impl Fn() -> Option<WaitReader> {
        move || {
            let started = Instant::now();
            let read: WaitReader = Box::new(move |_| {
                let engine = ThreadTimes {
                    ran: started.elapsed().mul_f64(1.0 - share),
                    waited: started.elapsed().mul_f64(share),
                    runnable: share > 0.0,
                };
                Some(HashMap::from([(1, engine), (2, ThreadTimes::default())]))
            });
            Some(read)
        }
    }

    #[test]
    fn reads_how_long_each_thread_ran_and_waited() {
        let root = temp_root("schedstat");
        let write = |thread: &str, schedstat: &str, stat: &str| {
            std::fs::create_dir_all(root.join(thread)).unwrap();
            std::fs::write(root.join(thread).join("schedstat"), schedstat).unwrap();
            std::fs::write(root.join(thread).join("stat"), stat).unwrap();
        };
        write(
            "100",
            "5000000 1500000000 12\n",
            "100 (tw (engine) R) R 1 100 100 0\n",
        );
        write("101", "7 0 1\n", "101 (sh) S 1 100 100 0\n");
        write("self", "1 2 3\n", "1 (x) R\n");
        // A thread that ended after the listing.
        std::fs::create_dir_all(root.join("103")).unwrap();
        let threads = thread_times(&root);
        let engine = ThreadTimes {
            ran: Duration::from_millis(5),
            waited: Duration::from_millis(1500),
            runnable: true,
        };
        let shell = ThreadTimes {
            ran: Duration::from_nanos(7),
            waited: Duration::ZERO,
            runnable: false,
        };
        assert_eq!(threads, Some(HashMap::from([(100, engine), (101, shell)])));

        // A reading that leaves out a thread fails as a whole.
        write("102", "garbage\n", "102 (sh) S\n");
        assert_eq!(thread_times(&root), None);
        assert_eq!(thread_times(&root.join("missing")), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A background watchdog that reads every `every` from `readings` and
    /// fails after the last.
    fn scripted(every: Duration, readings: Vec<Option<HashMap<u32, ThreadTimes>>>) -> Waiting {
        let mut readings = readings.into_iter();
        let read: WaitReader = Box::new(move |_| readings.next().flatten());
        Waiting::new(read, 1, every)
    }

    fn armed_at(at: Instant, limit: Duration) -> Armed {
        Armed {
            limit,
            deadline: at + limit,
            latest: at + limit * BACKGROUND_STRETCH,
            arm: 1,
        }
    }

    fn seconds(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// A reading of one thread that waits for a CPU, counted up to `s`.
    fn waited(s: u64) -> Option<HashMap<u32, ThreadTimes>> {
        thread(Duration::ZERO, seconds(s), true)
    }

    fn thread(
        ran: Duration,
        waited: Duration,
        runnable: bool,
    ) -> Option<HashMap<u32, ThreadTimes>> {
        let times = ThreadTimes {
            ran,
            waited,
            runnable,
        };
        Some(HashMap::from([(1, times)]))
    }

    #[test]
    fn a_failed_reading_counts_no_wait_twice() {
        let readings = vec![waited(20), waited(21), None, waited(21), waited(23)];
        let mut waiting = scripted(seconds(1), readings);
        let start = Instant::now();
        let mut armed = armed_at(start, seconds(30));
        waiting.check(&mut armed, start);
        waiting.check(&mut armed, start + seconds(1));
        assert_eq!(armed.deadline, start + seconds(31));
        // Without a reading the wait from before does not count again.
        waiting.check(&mut armed, start + seconds(2));
        waiting.check(&mut armed, start + seconds(3));
        assert_eq!(armed.deadline, start + seconds(31));
        waiting.check(&mut armed, start + seconds(4));
        assert_eq!(armed.deadline, start + seconds(33));
    }

    #[test]
    fn stops_a_waiting_plugin_right_at_the_stretched_limit() {
        // A plugin that only waits, read every 2 s, with 3 s at the most.
        let mut waiting = scripted(seconds(2), vec![waited(0), waited(2), waited(4)]);
        let start = Instant::now();
        let mut armed = armed_at(start, Duration::from_millis(300));
        assert_eq!(waiting.check(&mut armed, start), start + seconds(2));
        // The next reading would come after the stretched limit.
        assert_eq!(
            waiting.check(&mut armed, start + seconds(2)),
            start + seconds(3)
        );
        assert_eq!(
            waiting.check(&mut armed, start + seconds(3)),
            start + seconds(3)
        );
    }

    #[test]
    fn waits_for_a_thread_that_waits_for_a_cpu_at_the_deadline() {
        let ms = Duration::from_millis;
        // The engine thread runs until 1.5 s and then waits for a CPU until
        // 5 s, which the kernel counts only when it runs again.
        let mut waiting = scripted(
            seconds(1),
            vec![
                thread(ms(0), ms(0), true),
                thread(ms(1000), ms(0), true),
                thread(ms(1500), ms(0), true),
                thread(ms(1500), ms(0), true),
                thread(ms(1500), ms(0), true),
                thread(ms(1600), ms(3500), true),
            ],
        );
        let start = Instant::now();
        let at = |s| start + seconds(s);
        let mut armed = armed_at(start, seconds(2));
        assert_eq!(waiting.check(&mut armed, at(0)), at(1));
        assert_eq!(waiting.check(&mut armed, at(1)), at(2));
        // Past the deadline it may wait right now, and then it still waits.
        assert_eq!(waiting.check(&mut armed, at(2)), at(3));
        assert_eq!(waiting.check(&mut armed, at(3)), at(4));
        assert_eq!(waiting.check(&mut armed, at(4)), at(5));
        // It ran, and its wait counts.
        assert_eq!(waiting.check(&mut armed, at(5)), at(6));
        assert_eq!(armed.deadline, start + ms(5500));
    }

    #[test]
    fn stops_a_looping_plugin_one_reading_after_its_deadline() {
        let ran = |s| thread(seconds(s), Duration::ZERO, true);
        let mut waiting = scripted(seconds(1), vec![ran(0), ran(1), ran(2), ran(3)]);
        let start = Instant::now();
        let at = |s| start + seconds(s);
        let mut armed = armed_at(start, seconds(2));
        assert_eq!(waiting.check(&mut armed, at(0)), at(1));
        assert_eq!(waiting.check(&mut armed, at(1)), at(2));
        // It may wait for a CPU right now.
        assert_eq!(waiting.check(&mut armed, at(2)), at(3));
        // It ran meanwhile.
        assert_eq!(waiting.check(&mut armed, at(3)), at(3));
    }

    #[test]
    fn stops_a_sleeping_plugin_at_its_deadline() {
        let slept = || thread(seconds(1), Duration::ZERO, false);
        let mut waiting = scripted(seconds(1), vec![slept(), slept(), slept()]);
        let start = Instant::now();
        let at = |s| start + seconds(s);
        let mut armed = armed_at(start, seconds(2));
        assert_eq!(waiting.check(&mut armed, at(0)), at(1));
        assert_eq!(waiting.check(&mut armed, at(1)), at(2));
        assert_eq!(waiting.check(&mut armed, at(2)), at(2));
    }

    #[test]
    fn stops_a_looping_plugin_at_its_deadline_where_the_kernel_counts_nothing() {
        // A kernel without schedstats or delay accounting before 5.14 writes
        // zeros, also for a thread that loops.
        let zeros = || thread(Duration::ZERO, Duration::ZERO, true);
        let mut waiting = scripted(seconds(1), vec![zeros(), zeros(), zeros(), zeros()]);
        let start = Instant::now();
        let at = |s| start + seconds(s);
        let mut armed = armed_at(start, seconds(2));
        assert_eq!(waiting.check(&mut armed, at(0)), at(1));
        assert_eq!(waiting.check(&mut armed, at(1)), at(2));
        assert_eq!(waiting.check(&mut armed, at(2)), at(2));
    }

    #[test]
    fn a_background_plugin_gets_the_time_it_waited_for_a_cpu() {
        let root = temp_root("waited");
        // The model loads in 1.2 s, four times its limit.
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame\nsleep 1.2\ncat loaded.frame\n{HANG}"),
            &[
                ("initialize.frame", response(1, json!({}))),
                ("loaded.frame", response(2, json!({"loaded": true}))),
            ],
        );
        // Busy cores leave it a tenth of the time.
        let (mut process, _) = start_fake_with(&plugin, &root, FAST, &waiting(0.9)).unwrap();
        let started = Instant::now();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert_eq!(loaded.unwrap(), json!({"loaded": true}));
        assert!(started.elapsed() > Duration::from_secs(1));
        drop(process);

        // In the foreground the limit is wall time, as before.
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert!(
            matches!(loaded, Err(PluginError::TimedOut(_))),
            "{loaded:?}"
        );
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_background_plugin_that_sleeps() {
        let root = temp_root("background-silent");
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame\n{HANG}"),
            &[("initialize.frame", response(1, json!({})))],
        );
        // A plugin that sleeps or deadlocks waits for no CPU.
        let (mut process, _) = start_fake_with(&plugin, &root, FAST, &waiting(0.0)).unwrap();
        let started = Instant::now();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert!(
            matches!(loaded, Err(PluginError::TimedOut(_))),
            "{loaded:?}"
        );
        assert!(started.elapsed() < FAST.load_model * BACKGROUND_STRETCH);
        assert!(killed(&process));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_background_plugin_that_waits_forever() {
        let root = temp_root("background-stretch");
        let plugin = fake_plugin(
            &root,
            &format!("cat initialize.frame\n{HANG}"),
            &[("initialize.frame", response(1, json!({})))],
        );
        // A loop on cores that stay busy, or more busy threads than cores.
        let (mut process, _) = start_fake_with(&plugin, &root, FAST, &waiting(1.0)).unwrap();
        let started = Instant::now();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert!(
            matches!(loaded, Err(PluginError::TimedOut(_))),
            "{loaded:?}"
        );
        let stretched = FAST.load_model * BACKGROUND_STRETCH;
        assert!(started.elapsed() >= stretched);
        assert!(started.elapsed() < stretched * 2);
        assert!(killed(&process));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stops_a_background_plugin_that_loops() {
        let root = temp_root("background-loop");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame\nwhile :; do :; done",
            &[("initialize.frame", response(1, json!({})))],
        );
        let (mut process, _) = start_fake_with(&plugin, &root, FAST, &kernel).unwrap();
        let started = Instant::now();
        let loaded = process.call("transcription.loadModel", json!({}), &mut |_, _| {});
        assert!(
            matches!(loaded, Err(PluginError::TimedOut(_))),
            "{loaded:?}"
        );
        // On idle cores right after the limit, on busy ones at the latest
        // after the stretched limit.
        assert!(started.elapsed() < FAST.load_model * BACKGROUND_STRETCH * 2);
        assert!(killed(&process));
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    /// One CPU, for `sched_setaffinity`.
    fn only_cpu(cpu: usize) -> libc::cpu_set_t {
        // SAFETY: cpu_set_t is a plain bit set, and all zeros is empty.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: CPU_SET only writes a bit of `set`.
        unsafe { libc::CPU_SET(cpu, &mut set) };
        set
    }

    #[test]
    fn a_background_plugin_on_a_busy_cpu_is_not_stopped() {
        // Without the kernel's count of the waits the limit is wall time. A
        // kernel that does not count them writes zeros, see `Waiting`.
        let counted = std::fs::read_to_string("/proc/thread-self/schedstat")
            .is_ok_and(|schedstat| schedstat.trim() != "0 0 0");
        if !counted {
            return;
        }
        // The loop next to the plugin runs at the test's priority, which
        // needs to be well above the plugin's.
        // SAFETY: getpriority has no preconditions.
        if unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } > 10 {
            return;
        }
        let root = temp_root("busy-cpu");
        // The plugin loops until the test lets it answer.
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame\nwhile [ ! -e go ]; do :; done\nexec cat loaded.frame",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("loaded.frame", response(2, json!({"loaded": true}))),
            ],
        );
        let (mut process, _) = start_fake_with(&plugin, &root, FAST, &kernel).unwrap();

        // It shares one CPU with a loop at normal priority, which leaves it
        // about 1.5 % of that CPU.
        // SAFETY: sched_getcpu has no preconditions.
        let cpu = unsafe { libc::sched_getcpu() };
        let set = only_cpu(usize::try_from(cpu).unwrap_or(0));
        let pid = lock(&process.child).id() as libc::pid_t;
        let size = std::mem::size_of::<libc::cpu_set_t>();
        // SAFETY: `set` is a valid CPU set of `size` bytes.
        if unsafe { libc::sched_setaffinity(pid, size, &set) } != 0 {
            return;
        }
        let mut busy = Command::new("sh");
        busy.args(["-c", "while :; do :; done"]);
        // SAFETY: the closure runs between fork and exec and only calls
        // sched_setaffinity, which is async-signal-safe.
        unsafe {
            busy.pre_exec(move || {
                libc::sched_setaffinity(0, size, &set);
                Ok(())
            });
        }
        let mut busy = busy.spawn().unwrap();

        // The plugin may answer 1.2 s after the call starts at the earliest.
        let go = plugin.dir.join("go");
        let started = Instant::now();
        let letting = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            std::fs::write(go, "").unwrap();
        });
        let limit = Duration::from_millis(500);
        let loaded =
            process.call_with_limit("transcription.loadModel", json!({}), limit, &mut |_, _| {});
        let elapsed = started.elapsed();
        let _ = busy.kill();
        let _ = busy.wait();
        letting.join().unwrap();
        assert_eq!(loaded.unwrap(), json!({"loaded": true}));
        assert!(elapsed > limit * 2, "{elapsed:?}");
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    fn notification(method: &str, params: Value) -> Vec<u8> {
        frame(json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    #[test]
    fn streams_audio_and_hands_on_the_text_so_far() {
        let root = temp_root("stream");
        let plugin = fake_plugin(
            &root,
            // The answer to `transcription.end` comes only after the host read
            // the partials, as from a service that waits for the commit.
            "cat initialize.frame begin.frame partials.frame
             sleep 1
             cat end.frame
             exec cat > input",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                (
                    "partials.frame",
                    [
                        notification(
                            "transcription.partial",
                            json!({"requestId": "dictation-2", "text": "Hello"}),
                        ),
                        notification(
                            "transcription.partial",
                            json!({"requestId": "other", "text": "Not ours"}),
                        ),
                        notification(
                            "transcription.partial",
                            json!({"requestId": "dictation-2", "text": "Hello there"}),
                        ),
                    ]
                    .concat(),
                ),
                ("end.frame", response(3, json!({"text": "Hello there."}))),
            ],
        );
        let limits = Limits {
            transcribe_base: Duration::from_secs(5),
            ..FAST
        };
        let (mut process, _) = start_fake(&plugin, &root, limits).unwrap();
        let options = TranscriptionOptions {
            language: Some("en".into()),
            ..TranscriptionOptions::default()
        };
        let ticket = process.begin_stream(&options).unwrap();
        process.stream_audio(ticket, &[0.25; 2000]).unwrap();
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while events.len() < 2 && Instant::now() < deadline {
            process
                .stream_events(ticket, &mut |event| events.push(event))
                .unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            events,
            [
                StreamEvent::Partial("Hello".into()),
                StreamEvent::Partial("Hello there".into())
            ]
        );
        // Nothing else waits, so the call returns at once.
        let started = Instant::now();
        process
            .stream_events(ticket, &mut |event| events.push(event))
            .unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(events.len(), 2);
        process.stream_audio(ticket, &[0.5; 400]).unwrap();
        let result = process.finish_stream(ticket, 2400, &mut |_| {}).unwrap();
        assert_eq!(result["text"], "Hello there.");
        drop(process);

        let bytes = std::fs::read(plugin.dir.join("input")).unwrap();
        let mut reader = bytes.as_slice();
        let mut audio = Vec::new();
        let mut methods = Vec::new();
        let mut begin = Value::Null;
        while let Ok(Some(frame)) = read_frame(&mut reader) {
            match frame {
                Frame::Json(message) => {
                    if message["method"] == "transcription.begin" {
                        begin = message["params"].clone();
                    }
                    methods.push(message["method"].clone());
                }
                Frame::Pcm(samples) => audio.extend(samples),
            }
        }
        // Only a stream is live; a transcription after the fact leaves it
        // out, see `sends_language_hints_and_translation`.
        assert_eq!(
            begin,
            json!({"requestId": "dictation-2", "language": "en", "live": true})
        );
        assert_eq!(audio.len(), 2400);
        assert_eq!(audio[1999], 0.25);
        assert_eq!(audio[2000], 0.5);
        assert_eq!(
            methods,
            [
                "initialize",
                "transcription.begin",
                "transcription.end",
                "shutdown"
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reports_a_stream_that_broke_off_and_a_plugin_that_exited() {
        let root = temp_root("stream-broken");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame interrupted.frame
sleep 0.5",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                (
                    "interrupted.frame",
                    notification(
                        "transcription.interrupted",
                        json!({"requestId": "dictation-2", "message": "Connection reset"}),
                    ),
                ),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let ticket = process
            .begin_stream(&TranscriptionOptions::default())
            .unwrap();
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let ended = loop {
            match process.stream_events(ticket, &mut |event| events.push(event)) {
                Ok(()) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                ended => break ended,
            }
        };
        assert_eq!(
            events,
            [StreamEvent::Interrupted("Connection reset".into())]
        );
        assert!(matches!(ended, Err(PluginError::Protocol(_))), "{ended:?}");
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cancels_a_stream_also_with_a_plugin_that_does_not_know_how() {
        let root = temp_root("stream-cancel");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame unknown.frame
exec cat > input",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                (
                    "unknown.frame",
                    frame(json!({"jsonrpc": "2.0", "id": 3, "error": {
                        "code": -32601, "message": "unknown method transcription.cancel"
                    }})),
                ),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let ticket = process
            .begin_stream(&TranscriptionOptions::default())
            .unwrap();
        process.cancel_stream(ticket).unwrap();
        // Once is enough.
        process.cancel_stream(ticket).unwrap();
        drop(process);
        let cancel = &requests(&plugin)[2];
        assert_eq!(cancel["method"], "transcription.cancel");
        assert_eq!(cancel["params"], json!({"requestId": "dictation-2"}));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_replaced_stream_no_longer_reaches_the_plugin() {
        let root = temp_root("stream-replaced");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame begin2.frame
exec cat > input",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                ("begin2.frame", response(3, json!({}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let options = TranscriptionOptions::default();
        let old = process.begin_stream(&options).unwrap();
        // A dictation cancelled and started again: the new stream opens
        // before the old one got to its last audio and its cancel.
        let new = process.begin_stream(&options).unwrap();
        assert_ne!(old, new);
        assert!(process.stream_audio(old, &[0.25; 1600]).is_err());
        assert!(process.stream_events(old, &mut |_| {}).is_err());
        assert!(process.finish_stream(old, 1600, &mut |_| {}).is_err());
        process.cancel_stream(old).unwrap();
        process.stream_audio(new, &[0.5; 1600]).unwrap();
        drop(process);

        let bytes = std::fs::read(plugin.dir.join("input")).unwrap();
        let mut reader = bytes.as_slice();
        let mut audio = Vec::new();
        let mut methods = Vec::new();
        while let Ok(Some(frame)) = read_frame(&mut reader) {
            match frame {
                Frame::Json(message) => methods.push(message["method"].clone()),
                Frame::Pcm(samples) => audio.extend(samples),
            }
        }
        // Only the new stream's audio, and no cancel.
        assert_eq!(audio, vec![0.5; 1600]);
        assert_eq!(
            methods,
            [
                "initialize",
                "transcription.begin",
                "transcription.begin",
                "shutdown"
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn keeps_what_a_new_stream_reports_before_it_opened() {
        let root = temp_root("stream-early");
        let interrupted = |id: &str, message: &str| {
            notification(
                "transcription.interrupted",
                json!({"requestId": id, "message": message}),
            )
        };
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame begin2.frame
sleep 5",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                // The replaced stream's last words, and the new stream, whose
                // service dropped it as soon as it opened, before the answer.
                (
                    "begin2.frame",
                    [
                        interrupted("dictation-2", "Old stream"),
                        notification(
                            "transcription.partial",
                            json!({"requestId": "dictation-2", "text": "Old text"}),
                        ),
                        interrupted("dictation-3", "Connection closed"),
                        response(3, json!({})),
                    ]
                    .concat(),
                ),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let options = TranscriptionOptions::default();
        let old = process.begin_stream(&options).unwrap();
        let new = process.begin_stream(&options).unwrap();
        assert!(process.stream_events(old, &mut |_| {}).is_err());
        let mut events = Vec::new();
        process
            .stream_events(new, &mut |event| events.push(event))
            .unwrap();
        assert_eq!(
            events,
            [StreamEvent::Interrupted("Connection closed".into())]
        );
        // Once.
        process
            .stream_events(new, &mut |event| events.push(event))
            .unwrap();
        assert_eq!(events.len(), 1);
        drop(process);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_transcription_closes_the_open_stream() {
        let root = temp_root("stream-transcribed");
        let plugin = fake_plugin(
            &root,
            "cat initialize.frame begin.frame begin2.frame end.frame
exec cat > input",
            &[
                ("initialize.frame", response(1, json!({}))),
                ("begin.frame", response(2, json!({}))),
                ("begin2.frame", response(3, json!({}))),
                ("end.frame", response(4, json!({"text": "Hello"}))),
            ],
        );
        let (mut process, _) = start_fake(&plugin, &root, FAST).unwrap();
        let ticket = process
            .begin_stream(&TranscriptionOptions::default())
            .unwrap();
        process.transcribe(&[0.0; 1600], None).unwrap();
        assert!(process.stream_audio(ticket, &[0.25; 1600]).is_err());
        process.cancel_stream(ticket).unwrap();
        drop(process);
        let methods: Vec<Value> = requests(&plugin)
            .iter()
            .map(|r| r["method"].clone())
            .collect();
        assert!(
            !methods.contains(&json!("transcription.cancel")),
            "{methods:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
