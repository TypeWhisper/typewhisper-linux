//! The text of a dictation while the user speaks, for a local engine that
//! does not stream, as on macOS and Windows: every 1.5 seconds a local
//! engine transcribes the last ten seconds of the recording again, and the
//! texts join into one, see [`super::stabilize`]. The dictation's result
//! still comes from its engine, once the recording has stopped.
//!
//! Following the dictation's engine, the preview runs on the dictation's own
//! plugin, so no second model takes memory; its lock keeps the two apart,
//! and a preview that runs when the recording stops ends before the
//! dictation's transcription begins. An engine of its own runs in a plugin
//! process at the lowest priority, for the dictation only.
//!
//! A preview waits at least as long as the last one took before the next
//! one, so a slow model takes at most half of the computer's time, and it
//! runs only while the window holds speech.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk::gio;
use tw_plugin_host::{InstalledPlugin, PluginProcess, StreamEvent};
use tw_plugin_protocol::TranscriptionOptions;

use super::super::{
    App, CallError, Plugin, configure_plugin, files, is_transcription, load_model, managed_models,
    models, vocabulary,
};
use super::stabilize::{Activity, Tracker};
use super::{Command, Flags, POLL};
use crate::engine_setup::ModelInfo;
use crate::languages::{self, LanguageSelection, Task};
use crate::managed::{Refusal, Restrictions};

/// How long the recording runs before the first preview, and the time
/// between the start of one and the next, as on Windows.
const INTERVAL: Duration = Duration::from_millis(1500);
/// A preview transcribes the last ten seconds of the recording, as on macOS.
const WINDOW: usize = 10 * 16_000;
/// Less than half a second holds too little for a text.
const LEAST: usize = 8_000;
/// After this many failed previews in a row, the dictation has none.
const FAILURES: u32 = 3;

/// Which engine previews the dictation's text.
#[derive(Clone, Debug)]
pub(super) enum Engine {
    /// The dictation's own plugin, once its model is ready.
    Dictation,
    /// An engine of its own, in a plugin process of its own.
    Own(Box<InstalledPlugin>),
}

/// The setting's value for following the dictation's engine.
pub(crate) const MATCH_DICTATION: &str = "";

/// The engine that previews a dictation on `engine`, as the user chose:
/// the dictation's engine, or another of the installed `plugins` that is
/// local. `None` where none previews: the dictation's engine sends its audio
/// to a service, or the chosen one is not installed, not local, without a
/// downloaded model, turned off or not allowed. A cloud engine would get the
/// audio every few seconds, so none previews a dictation, as on macOS and
/// Windows.
pub(super) fn engine(
    app: &App,
    plugins: &[InstalledPlugin],
    chosen: &str,
    engine: Option<&InstalledPlugin>,
) -> Option<Engine> {
    let restrictions = app.restrictions();
    let settings = app.settings.borrow();
    choose(
        plugins,
        chosen,
        engine,
        &restrictions,
        |id| settings.plugin_enabled(id),
        |plugin| has_model(app, plugin),
    )
}

/// [`engine`], with the managed `restrictions`, whether the user has a
/// plugin on, and whether a local engine `has_model` to preview with.
fn choose(
    plugins: &[InstalledPlugin],
    chosen: &str,
    engine: Option<&InstalledPlugin>,
    restrictions: &Restrictions,
    enabled: impl Fn(&str) -> bool,
    has_model: impl Fn(&InstalledPlugin) -> Option<bool>,
) -> Option<Engine> {
    let dictation = engine?;
    if chosen == MATCH_DICTATION || chosen == dictation.manifest.id {
        return is_local(dictation).then_some(Engine::Dictation);
    }
    let own = plugins
        .iter()
        .find(|plugin| plugin.manifest.id == chosen)
        .filter(|plugin| can_preview(plugin))
        .cloned()?;
    // A plugin the user turned off does not start, as for a dictation.
    if !enabled(chosen) {
        eprintln!("typewhisper: the preview engine {chosen} is turned off");
        return None;
    }
    if let Some(refusal) = refusal(restrictions, &own) {
        eprintln!(
            "typewhisper: the managed settings do not offer the preview engine: {}",
            refusal.text()
        );
        return None;
    }
    // Not known yet, it starts, and its models are known from then on.
    if has_model(&own) == Some(false) {
        eprintln!("typewhisper: the preview engine {chosen} has no downloaded model");
        return None;
    }
    Some(Engine::Own(Box::new(own)))
}

/// Whether the local `engine` has a downloaded model to preview with, as
/// far as the app knows: `None` until its plugin has listed its models.
pub(crate) fn has_model(app: &App, engine: &InstalledPlugin) -> Option<bool> {
    {
        // The dictation's engine, as it runs.
        let setup = app.setup.borrow();
        if setup
            .engine()
            .is_some_and(|e| e.manifest.id == engine.manifest.id)
            && !setup.models().is_empty()
        {
            return Some(setup.models().iter().any(previews_with));
        }
    }
    files::has_model(app, engine, previews_with)
}

/// A model that previews: downloaded, and not one that streams.
fn previews_with(model: &ModelInfo) -> bool {
    model.installed && !model.streams
}

/// Why the managed `restrictions` do not let `plugin` preview a dictation,
/// when it runs as an engine of its own; also checked again when they
/// change during the dictation.
pub(in crate::app) fn refusal(
    restrictions: &Restrictions,
    plugin: &InstalledPlugin,
) -> Option<Refusal> {
    let manifest = &plugin.manifest;
    restrictions
        .plugin(&manifest.id, &manifest.locality, &manifest.categories)
        .or_else(|| restrictions.engine(&manifest.id, &manifest.locality))
}

/// The engine runs on this computer.
pub(crate) fn is_local(engine: &InstalledPlugin) -> bool {
    engine.manifest.locality == "local"
}

/// Whether `plugin` can preview the text of a dictation: a local engine
/// that runs with this version.
pub(crate) fn can_preview(plugin: &InstalledPlugin) -> bool {
    is_local(plugin) && is_transcription(plugin) && plugin.is_compatible()
}

/// What a preview asks of an engine of its own with `model`: the part of
/// the user's `selection` of spoken languages that the model takes, as for
/// a dictation, and the engine's dictionary terms, `prompt`, without a
/// translation.
fn own_options(
    selection: &LanguageSelection,
    model: &ModelInfo,
    prompt: Option<String>,
) -> TranscriptionOptions {
    TranscriptionOptions {
        prompt,
        ..languages::options(selection, Task::Transcribe, &model.languages)
    }
}

/// Starts `engine` at the lowest priority with the model that previews
/// best, see [`preview_model`], for one dictation's preview, and returns it
/// with what the preview asks of that model.
pub(super) async fn start_own(
    app: &App,
    engine: &InstalledPlugin,
) -> Result<(Plugin, TranscriptionOptions), String> {
    let started = engine.clone();
    let (process, mut listed) = gio::spawn_blocking(move || {
        let data = tw_platform::plugin_data_dir(&started.manifest.id).map_err(|e| e.to_string())?;
        let (process, info) =
            PluginProcess::start_in_background(&started, &data, env!("CARGO_PKG_VERSION"))
                .map_err(|e| e.to_string())?;
        let listed = models(&info, process.spoken_languages()).unwrap_or_default();
        Ok::<_, String>((process, listed))
    })
    .await
    .unwrap_or_else(|_| Err("the plugin host crashed".into()))?;
    let takes_settings = process.takes_settings();
    let plugin: Plugin = Arc::new(Mutex::new(process));
    let selection = app.language_selection();
    let loaded = async {
        // The settings may bring the plugin's models, which then count, as
        // for a dictation; the managed settings apply to them there.
        let configured = if takes_settings {
            configure_plugin(app, engine, Arc::clone(&plugin), None)
                .await
                .map_err(error_text)?
                .models
        } else {
            None
        };
        match configured {
            Some(models) => listed = models,
            None => managed_models(app, engine, &mut listed)?,
        }
        files::listed_for_preview(app, engine, &listed);
        let model = preview_model(&listed, &selection)
            .ok_or_else(|| "the preview engine has no downloaded model".to_owned())?;
        let options = own_options(
            &selection,
            &model,
            vocabulary::terms_prompt_for(app, engine),
        );
        load_model(engine, Arc::clone(&plugin), model)
            .await
            .map_err(error_text)?;
        Ok::<_, String>(options)
    }
    .await;
    match loaded {
        Ok(options) => Ok((plugin, options)),
        Err(error) => {
            stop(plugin);
            Err(error)
        }
    }
}

/// The downloaded model that previews best: the smallest one, as it is the
/// fastest, of those that know the languages of the user's `selection`. An
/// English model, such as Whisper's tiny.en, would hear German as English.
/// Without such a model, the smallest one, as before.
fn preview_model(models: &[ModelInfo], selection: &LanguageSelection) -> Option<ModelInfo> {
    models
        .iter()
        .filter(|model| previews_with(model))
        .min_by_key(|model| (!knows(model, selection), model.size_bytes))
        .cloned()
}

/// Whether `model` knows every language of `selection`. Where the engine
/// detects the language, a model that knows more than English.
fn knows(model: &ModelInfo, selection: &LanguageSelection) -> bool {
    let codes = selection.codes();
    if codes.is_empty() {
        return !model.english_only;
    }
    match model.languages.supported_languages.as_deref() {
        // A model that does not list its languages.
        None => !model.english_only || codes.iter().all(|code| code == "en"),
        Some(supported) => selection.normalized_for(supported).codes().len() == codes.len(),
    }
}

fn error_text(error: CallError) -> String {
    match error {
        CallError::Failed(text) => text,
        CallError::NeedsKey => "the preview engine needs an API key".into(),
        CallError::Lost => "the preview engine stopped".into(),
    }
}

/// A plugin process of its own ends off the main thread, as it waits for the
/// plugin to exit.
pub(super) fn stop(plugin: Plugin) {
    drop(gio::spawn_blocking(move || drop(plugin)));
}

/// The worker: keeps the last ten seconds of the recording, and transcribes
/// them for the preview once the plugin has come, until the recording
/// stops or the dictation ends. A plugin of its own ends with it.
pub(super) fn run(
    flags: &Arc<Flags>,
    own: bool,
    commands: &mpsc::Receiver<Command>,
    options: &TranscriptionOptions,
    events: &async_channel::Sender<StreamEvent>,
) {
    let mut preview = Preview::new(Arc::clone(flags), options.clone());
    let started = Instant::now();
    'work: loop {
        let wait = preview
            .due(started)
            .saturating_duration_since(Instant::now())
            .min(POLL)
            .max(Duration::from_millis(1));
        let mut command = match commands.recv_timeout(wait) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // What came meanwhile counts too, the samples and the plugin.
        loop {
            if preview.is_over() {
                break 'work;
            }
            if let Some(command) = command.take()
                && !preview.take(command)
            {
                break 'work;
            }
            match commands.try_recv() {
                Ok(next) => command = Some(next),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'work,
            }
        }
        if Instant::now() < preview.due(started) {
            continue;
        }
        if let Some(text) = preview.transcribe()
            && let Some(shown) = preview.shown(&text)
            // Stopped while the engine transcribed, as by a cancel or the
            // managed settings: its text no longer shows.
            && !preview.is_stopped()
        {
            let _ = events.try_send(StreamEvent::Partial(shown));
        }
        if preview.failed {
            break;
        }
    }
    // An engine of its own ends with the dictation.
    if own && let Some(plugin) = preview.plugin.take() {
        drop(plugin);
    }
}

/// Why a preview gives no result: the dictation's engine transcribes the
/// whole recording.
pub(super) const PREVIEW_ONLY: &str = "the live text only previews the dictation";

/// The worker's side of the preview.
struct Preview {
    flags: Arc<Flags>,
    options: TranscriptionOptions,
    plugin: Option<Plugin>,
    /// The last [`WINDOW`] samples of the recording.
    window: Vec<f32>,
    /// How many samples of the recording came in.
    heard: usize,
    /// When the next preview may begin, after the first one.
    next: Option<Instant>,
    tracker: Tracker,
    failures: u32,
    failed: bool,
}

impl Preview {
    fn new(flags: Arc<Flags>, options: TranscriptionOptions) -> Self {
        Self {
            flags,
            options,
            plugin: None,
            window: Vec::with_capacity(WINDOW * 2),
            heard: 0,
            next: None,
            tracker: Tracker::default(),
            failures: 0,
            failed: false,
        }
    }

    /// The dictation was cancelled or its recording stopped: no preview
    /// begins any more.
    fn is_over(&self) -> bool {
        self.is_stopped() || self.flags.recorded.load(Ordering::SeqCst)
    }

    /// The dictation was cancelled, or its preview stopped. The text of a
    /// preview that ends only as the recording stopped still shows: it is
    /// the newest one.
    fn is_stopped(&self) -> bool {
        self.flags.stopped.load(Ordering::SeqCst)
    }

    /// Takes a command of the dictation; false when the preview ends.
    fn take(&mut self, command: Command) -> bool {
        match command {
            Command::Audio(samples) => self.audio(&samples),
            Command::Plugin(plugin) => self.plugin = Some(plugin),
            Command::Options(options) => self.options = options,
            Command::Finish { reply, .. } => {
                let _ = reply.send(Err(PREVIEW_ONLY.into()));
                return false;
            }
            Command::Cancel => return false,
        }
        true
    }

    fn audio(&mut self, samples: &[f32]) {
        self.heard += samples.len();
        self.window.extend_from_slice(samples);
        // Dropping the old samples only now and then keeps it cheap.
        if self.window.len() >= WINDOW * 2 {
            self.window.drain(..self.window.len() - WINDOW);
        }
    }

    /// The text to show for a preview's `text`; `None` when it shows
    /// already. While the window holds the whole recording, its text is the
    /// newest reading of it and replaces the text so far; once the recording
    /// is longer, the window's text replaces only the end of it.
    fn shown(&mut self, text: &str) -> Option<String> {
        if self.heard > WINDOW {
            self.tracker.window_text(text)
        } else {
            self.tracker.whole_text(text)
        }
    }

    /// When the next preview may begin.
    fn due(&self, started: Instant) -> Instant {
        self.next.unwrap_or(started + INTERVAL)
    }

    /// Transcribes the last ten seconds, unless they hold no speech, their
    /// text shows nowhere now, or the recording stopped meanwhile.
    fn transcribe(&mut self) -> Option<String> {
        let plugin = self.plugin.clone()?;
        let window = &self.window[self.window.len().saturating_sub(WINDOW)..];
        let began = Instant::now();
        let hidden = self.flags.hidden.load(Ordering::SeqCst);
        if hidden || window.len() < LEAST || !Activity::of(window).worth_previewing() {
            self.next = Some(began + INTERVAL);
            return None;
        }
        let result = match plugin.lock() {
            // Asked under the lock: the dictation's transcription may have
            // waited for it.
            Ok(_) if self.is_over() => return None,
            Ok(mut process) => process.transcribe_with(window, &self.options),
            Err(_) => {
                self.failed = true;
                return None;
            }
        };
        let took = began.elapsed();
        // At least as long a rest as the preview took.
        self.next = Some((began + INTERVAL).max(Instant::now() + took));
        match result {
            Ok(answer) => {
                self.failures = 0;
                answer["text"].as_str().map(str::to_owned)
            }
            Err(error) => {
                eprintln!("typewhisper: the live preview failed: {error}");
                self.failures += 1;
                // A plugin that is gone gives no preview any more; the
                // dictation's transcription finds out on its own.
                if self.failures >= FAILURES || !plugin_alive(&plugin) {
                    self.failed = true;
                }
                None
            }
        }
    }
}

/// Whether the plugin's process still runs.
fn plugin_alive(plugin: &Plugin) -> bool {
    plugin.lock().is_ok_and(|process| !process.has_exited())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_last_ten_seconds() {
        let mut preview = Preview::new(Arc::default(), TranscriptionOptions::default());
        for _ in 0..400 {
            preview.audio(&[0.1; 1600]);
        }
        assert!(preview.window.len() >= WINDOW && preview.window.len() < WINDOW * 2);
        preview.audio(&[0.5; 1600]);
        assert_eq!(preview.window.last(), Some(&0.5));
    }

    #[test]
    fn the_plugin_counts_also_between_samples() {
        let mut preview = Preview::new(Arc::default(), TranscriptionOptions::default());
        // Any plugin will do; it is never called here.
        let (plugin, input) = super::super::tests::fake_plugin("between");
        assert!(preview.take(Command::Audio(vec![0.0; 1600])));
        assert!(preview.take(Command::Plugin(Arc::clone(&plugin))));
        assert!(preview.take(Command::Audio(vec![0.0; 1600])));
        assert!(preview.plugin.is_some());
        assert_eq!(preview.window.len(), 3200);
        assert!(!preview.take(Command::Cancel));
        drop((preview, plugin));
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_window_of_the_whole_recording_replaces_the_text_so_far() {
        let mut preview = Preview::new(Arc::default(), TranscriptionOptions::default());
        preview.audio(&[0.2; 24_000]);
        assert_eq!(preview.shown("Hello.").as_deref(), Some("Hello."));
        preview.audio(&[0.2; 24_000]);
        // Kept steady, "Hello." would stay in front of it.
        assert_eq!(
            preview
                .shown("Hello there, how are you doing today?")
                .as_deref(),
            Some("Hello there, how are you doing today?")
        );
        assert_eq!(preview.shown("Hello there, how are you doing today?"), None);
        // Once the recording is longer than the window, the window joins
        // the text so far.
        preview.audio(&[0.2; WINDOW]);
        assert_eq!(
            preview
                .shown("how are you doing today? I am fine.")
                .as_deref(),
            Some("Hello there, how are you doing today? I am fine.")
        );
    }

    #[test]
    fn a_text_that_comes_after_a_stop_does_not_show() {
        // The plugin answers the preview's request only once the test lets
        // it, after the stop.
        let first = vec![serde_json::json!({})];
        let later = vec![serde_json::json!({}), serde_json::json!({"text": "hello"})];
        let (plugin, input, go) = super::super::tests::held_plugin("after-stop", first, later);
        let flags = Arc::new(Flags::default());
        let (commands, received) = mpsc::channel();
        let (events, shown) = async_channel::unbounded();
        let worker = {
            let flags = Arc::clone(&flags);
            std::thread::spawn(move || {
                run(
                    &flags,
                    false,
                    &received,
                    &TranscriptionOptions::default(),
                    &events,
                );
            })
        };
        commands.send(Command::Plugin(Arc::clone(&plugin))).unwrap();
        commands.send(Command::Audio(vec![0.2; 32_000])).unwrap();
        // The preview holds the plugin while it waits for the answer.
        let deadline = Instant::now() + Duration::from_secs(10);
        while plugin.try_lock().is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(plugin.try_lock().is_err(), "no preview began");
        // A cancel, or the managed settings.
        flags.stopped.store(true, Ordering::SeqCst);
        std::fs::write(go, "").unwrap();
        worker.join().unwrap();
        assert!(shown.try_recv().is_err());
        drop((commands, plugin));
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn waits_for_the_first_interval_and_then_for_the_last_preview() {
        let preview = Preview::new(Arc::default(), TranscriptionOptions::default());
        let started = Instant::now();
        assert_eq!(preview.due(started), started + INTERVAL);
    }

    #[test]
    fn silence_is_not_transcribed() {
        let mut preview = Preview::new(Arc::default(), TranscriptionOptions::default());
        preview.audio(&[0.0; 32_000]);
        // No plugin yet: nothing to transcribe with.
        assert_eq!(preview.transcribe(), None);
        assert!(preview.next.is_none());
    }

    fn engine(id: &str, locality: &str) -> InstalledPlugin {
        let manifest = serde_json::json!({
            "id": id, "name": id, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["transcription"], "locality": locality,
            "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        }
    }

    #[test]
    fn an_engine_of_its_own_previews_only_while_it_is_on_and_allowed() {
        let (whisper, parakeet) = ("com.typewhisper.whisper-cpp", "com.typewhisper.parakeet");
        let cloud = engine("com.example.cloud", "cloud");
        let local = engine(parakeet, "local");
        let own = engine(whisper, "local");
        let plugins = [cloud.clone(), local.clone(), own.clone()];
        let open = Restrictions::default();
        let on = |_: &str| true;
        let chosen = |chosen, dictation, restrictions, enabled: &dyn Fn(&str) -> bool| {
            let engine = choose(
                &plugins,
                chosen,
                Some(dictation),
                restrictions,
                enabled,
                |_| Some(true),
            );
            engine.map(|engine| match engine {
                Engine::Own(own) => own.manifest.id,
                Engine::Dictation => "dictation".to_owned(),
            })
        };
        // A local dictation engine previews on its own process, a cloud one
        // not at all, unless another engine is chosen.
        assert_eq!(
            chosen(MATCH_DICTATION, &local, &open, &on).as_deref(),
            Some("dictation")
        );
        assert_eq!(chosen(MATCH_DICTATION, &cloud, &open, &on), None);
        assert_eq!(
            chosen(whisper, &cloud, &open, &on).as_deref(),
            Some(whisper)
        );
        // Turned off, the chosen engine does not start, as for a dictation.
        assert_eq!(chosen(whisper, &cloud, &open, &|id| id != whisper), None);
        // Removed, or a cloud engine, as a backup from macOS may choose.
        assert_eq!(chosen("com.example.gone", &cloud, &open, &on), None);
        assert_eq!(chosen("com.example.cloud", &local, &open, &on), None);
        // The managed settings refuse it.
        let snapshot = tw_platform::policy::validate(tw_platform::policy::Reading::Object(
            serde_json::json!({"AllowedPlugins": ["com.example.cloud"]})
                .as_object()
                .unwrap()
                .clone(),
            Vec::new(),
        ));
        let managed = Restrictions::new(&snapshot);
        assert_eq!(refusal(&managed, &own), Some(Refusal::Plugin));
        assert_eq!(refusal(&open, &own), None);
        assert_eq!(chosen(whisper, &cloud, &managed, &on), None);
    }

    #[test]
    fn an_engine_of_its_own_without_a_downloaded_model_does_not_start() {
        let whisper = "com.typewhisper.whisper-cpp";
        let cloud = engine("com.example.cloud", "cloud");
        let plugins = [cloud.clone(), engine(whisper, "local")];
        let open = Restrictions::default();
        let starts = |has_model: Option<bool>| {
            choose(
                &plugins,
                whisper,
                Some(&cloud),
                &open,
                |_| true,
                |_| has_model,
            )
            .is_some()
        };
        assert!(starts(Some(true)));
        assert!(!starts(Some(false)));
        // Its models are not listed yet: it starts, and they are known then.
        assert!(starts(None));
    }

    #[test]
    fn a_preview_whose_text_shows_nowhere_waits() {
        let flags = Arc::new(Flags::default());
        let mut preview = Preview::new(Arc::clone(&flags), TranscriptionOptions::default());
        let (plugin, input) = super::super::tests::fake_plugin("hidden");
        assert!(preview.take(Command::Plugin(Arc::clone(&plugin))));
        preview.audio(&[0.2; 32_000]);
        // What the plugin got, once its script is there to keep it: at
        // first the start's request.
        let asked = || {
            if input.exists() {
                super::super::tests::received(&input).0.len()
            } else {
                0
            }
        };
        let got = |count: usize| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while asked() < count && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            asked()
        };
        let before = got(1);
        assert!(before > 0);
        flags.hidden.store(true, Ordering::SeqCst);
        assert_eq!(preview.transcribe(), None);
        // It looks again a little later, and asks nothing of the plugin.
        assert!(preview.next.is_some());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(asked(), before);
        // Once the text shows again, the preview goes on.
        flags.hidden.store(false, Ordering::SeqCst);
        preview.transcribe();
        assert!(got(before + 1) > before);
        drop((preview, plugin));
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }

    fn model(id: &str, size: u64, installed: bool) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            name: id.into(),
            english_only: false,
            recommended: false,
            size_bytes: size,
            installed,
            languages: Default::default(),
            streams: false,
        }
    }

    /// A model as Whisper lists an English one, such as tiny.en.
    fn english(id: &str, size: u64) -> ModelInfo {
        let mut english = model(id, size, true);
        english.english_only = true;
        english.languages.supported_languages = Some(vec!["en".into()]);
        english
    }

    #[test]
    fn prefers_the_smallest_downloaded_model() {
        let models = [
            model("large", 3_000, true),
            model("tiny", 100, false),
            model("small", 500, true),
        ];
        let auto = LanguageSelection::Auto;
        assert_eq!(preview_model(&models, &auto).unwrap().id, "small");
        assert!(preview_model(&[model("tiny", 1, false)], &auto).is_none());
    }

    #[test]
    fn prefers_a_model_that_knows_the_spoken_language() {
        let mut base = model("base", 140, true);
        base.languages.supported_languages = Some(vec!["de".into(), "en".into(), "fr".into()]);
        let models = [english("tiny.en", 75), base];
        let pick = |selection: LanguageSelection| preview_model(&models, &selection).unwrap().id;
        assert_eq!(pick(LanguageSelection::Exact("de".into())), "base");
        assert_eq!(
            pick(LanguageSelection::Hints(vec!["en".into(), "de".into()])),
            "base"
        );
        // The engine detects the language: not only English.
        assert_eq!(pick(LanguageSelection::Auto), "base");
        assert_eq!(pick(LanguageSelection::Exact("en".into())), "tiny.en");
        // No model knows the language: the smallest one, as before.
        let only_english = [english("tiny.en", 75), english("base.en", 140)];
        let japanese = LanguageSelection::Exact("ja".into());
        assert_eq!(
            preview_model(&only_english, &japanese).unwrap().id,
            "tiny.en"
        );
    }

    #[test]
    fn own_engines_get_the_options_of_their_model() {
        let mut base = model("base", 140, true);
        base.languages.supported_languages = Some(vec!["de".into(), "en".into()]);
        base.languages.supports_translation = true;
        let german = LanguageSelection::Exact("de".into());
        let own = own_options(&german, &base, Some("TypeWhisper".into()));
        assert!(!own.translate);
        assert_eq!(own.language.as_deref(), Some("de"));
        assert_eq!(own.prompt.as_deref(), Some("TypeWhisper"));
        // A model that does not know the language gets none, and one that
        // takes no language, as Parakeet, none either.
        assert_eq!(
            own_options(&german, &english("tiny.en", 75), None).language,
            None
        );
        base.languages.accepts_language = false;
        assert_eq!(own_options(&german, &base, None).language, None);
    }
}
