//! Audio ducking: the other apps play more quietly while a dictation
//! records, through the PulseAudio API as in `audio`.
//!
//! As on Windows, ducking lowers the volume of each other app's stream
//! instead of the output's, so that TypeWhisper's own sounds keep theirs. A
//! stream that starts during the recording is lowered too. The audio server
//! remembers an app's volume for its next stream, so every lowered volume is
//! written to a journal before it is set; the next start, and each later
//! recording, restore what a run that ended while ducked left lowered. A
//! volume that no longer matches the lowered one was changed by the user and
//! is kept.
//!
//! PipeWire lets a Flatpak app change only its own streams unless it may use
//! all devices; [`access`] asks the audio server which applies.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::introspect::SinkInputInfo;
use libpulse_binding::context::subscribe::{Facility, InterestMaskSet, Operation};
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::mainloop::standard::Mainloop;
use libpulse_binding::operation::State as OperationState;
use libpulse_binding::proplist::properties;
use libpulse_binding::time::MicroSeconds;
use libpulse_binding::volume::{ChannelVolumes, Volume};
use serde_json::{Value, json};

use crate::sound::STREAM_MARKER;

/// The full volume of a channel, `PA_VOLUME_NORM`.
const NORMAL: u32 = 0x10000;
/// Volumes this close count as the same. The audio server may round a
/// volume it was given.
const TOLERANCE: u32 = NORMAL / 1000;
/// How long the audio server may take to answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
/// How often a ducked session checks for new streams and commands.
const SESSION_STEP: Duration = Duration::from_millis(50);
/// How long a new stream keeps its volume before it is lowered. PipeWire
/// reports a new stream at volume 0, and sets the volume its app asked for
/// only after a few changes; a volume set before that is lost.
const SETTLE: Duration = Duration::from_millis(250);
/// How long the app keeps watching for an app's next stream after a
/// recording, or after a start that found volumes to restore. A player that
/// closed its stream while ducked opens a new one at the lowered volume,
/// often right after the recording, when media pause resumes it. Later
/// streams get their volume back with the next recording or start.
const RECOVERY_WATCH: Duration = Duration::from_secs(60);
/// The journal's name in the state folder.
pub const JOURNAL: &str = "ducking.json";

/// A playback stream of another app, as the audio server lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub index: u32,
    /// The name the audio server remembers the app's volume under, such as
    /// `sink-input-by-application-name:Firefox`.
    pub key: String,
    /// The volume of each channel, with `0x10000` as 100%.
    pub volume: Vec<u32>,
}

/// A lowered volume, kept in the journal until it is restored.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub saved: Vec<u32>,
    pub ducked: Vec<u32>,
}

/// A volume to set.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub index: u32,
    pub volume: Vec<u32>,
}

type SaveJournal = Box<dyn FnMut(&[Entry]) -> bool + Send>;

/// What ducking has lowered, apart from the audio server. It decides; the
/// caller lists the streams and sets the volumes it returns.
pub struct Ducking {
    /// Lowered by a run that ended while ducked, or by this run for a stream
    /// that ended before it was restored. The app's next stream starts with
    /// the lowered volume.
    pending: Vec<Entry>,
    /// The streams this recording lowered, by index.
    ducked: Vec<(u32, Entry)>,
    /// Restores asked of the audio server and not confirmed yet, by stream
    /// index. They stay in the journal, so that a crash or a lost connection
    /// meanwhile leaves them to the next start.
    restoring: Vec<(u32, Entry)>,
    /// What is left of each volume while ducked.
    factor: Option<f64>,
    save: SaveJournal,
}

impl Ducking {
    /// `previous` is the journal an earlier run left. `save` writes the
    /// journal and says whether it could; an empty list removes it.
    pub fn new(previous: Vec<Entry>, save: SaveJournal) -> Self {
        Self {
            pending: previous,
            ducked: Vec::new(),
            restoring: Vec::new(),
            factor: None,
            save,
        }
    }

    pub fn is_ducked(&self) -> bool {
        self.factor.is_some()
    }

    /// Whether the journal holds something to restore.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Whether `stream` is a stream of an app that was lowered, at the volume
    /// it was lowered to: one that a run left lowered, or another stream of
    /// an app this recording lowered. It is 0 when ducking mutes.
    pub fn expects(&self, stream: &Stream) -> bool {
        self.pending
            .iter()
            .chain(self.ducked.iter().map(|(_, e)| e))
            .any(|e| e.key == stream.key && same(&stream.volume, &e.ducked))
    }

    /// Restores the streams an earlier run left lowered. Entries whose app
    /// plays nothing now stay until it does. Like every change, the restores
    /// count once [`Ducking::confirm`] says the server made them.
    pub fn recover(&mut self, streams: &[Stream]) -> Vec<Change> {
        self.recover_except(streams, &[])
    }

    /// Like [`Ducking::recover`], and keeps the entries of the apps in
    /// `settling`, which have another stream that still settles: it may have
    /// the lowered volume too, and is restored once it has settled.
    pub fn recover_except(&mut self, streams: &[Stream], settling: &[String]) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut restoring = Vec::new();
        let before = self.pending.len();
        self.pending.retain(|entry| {
            // A stream at volume 0 may still be opening, as PipeWire reports
            // a new stream at 0 first; unless 0 is what it was lowered to,
            // it does not tell that the user changed the volume.
            let matching: Vec<&Stream> = streams
                .iter()
                .filter(|s| s.key == entry.key)
                .filter(|s| audible(s) || same(&s.volume, &entry.ducked))
                .collect();
            for stream in &matching {
                if same(&stream.volume, &entry.ducked) {
                    changes.push(Change {
                        index: stream.index,
                        volume: fit(&entry.saved, stream.volume.len()),
                    });
                    restoring.push((stream.index, entry.clone()));
                }
            }
            matching.is_empty() || settling.contains(&entry.key)
        });
        self.restoring.extend(restoring);
        if self.pending.len() != before {
            self.save();
        }
        changes
    }

    /// Lowers every stream to `factor` of its volume, from 0 to 1.
    pub fn duck(&mut self, factor: f64, streams: &[Stream]) -> Vec<Change> {
        if self.is_ducked() {
            return Vec::new();
        }
        self.factor = Some(factor.clamp(0.0, 1.0));
        self.recover_and_lower(streams, &[])
    }

    /// A stream that starts while ducked is lowered as well.
    pub fn add(&mut self, stream: &Stream) -> Vec<Change> {
        self.add_all(std::slice::from_ref(stream), &[])
    }

    /// Streams that start while ducked are lowered as well, together, so
    /// that two streams of an app that an earlier run left lowered are both
    /// lowered from the saved volume. `settling` is as for
    /// [`Ducking::recover_except`].
    pub fn add_all(&mut self, streams: &[Stream], settling: &[String]) -> Vec<Change> {
        if !self.is_ducked() {
            return Vec::new();
        }
        self.recover_and_lower(streams, settling)
    }

    /// A stream that ended while ducked. Its app starts its next stream with
    /// the lowered volume, so the entry waits for that.
    pub fn removed(&mut self, index: u32) {
        let Some(position) = self.ducked.iter().position(|(i, _)| *i == index) else {
            return;
        };
        let (_, entry) = self.ducked.remove(position);
        // Another stream of the same app may still hold the entry.
        if !self.ducked.iter().any(|(_, e)| *e == entry) {
            self.keep_pending(entry);
        }
        self.save();
    }

    /// Gives every lowered stream its volume back, unless the user changed
    /// it meanwhile. Another stream of a lowered app that ducking does not
    /// follow yet, such as one that opened a moment ago and still settles,
    /// got the lowered volume from the server, or still shows 0: its app's
    /// entry stays until that stream has settled and been restored.
    pub fn restore(&mut self, streams: &[Stream]) -> Vec<Change> {
        if !self.is_ducked() {
            return Vec::new();
        }
        let ducked = std::mem::take(&mut self.ducked);
        let followed: Vec<u32> = ducked.iter().map(|(index, _)| *index).collect();
        for stream in streams.iter().filter(|s| !followed.contains(&s.index)) {
            let inherited = ducked.iter().map(|(_, e)| e).find(|e| {
                e.key == stream.key && (!audible(stream) || same(&stream.volume, &e.ducked))
            });
            if let Some(entry) = inherited {
                self.keep_pending(entry.clone());
            }
        }
        let mut changes = Vec::new();
        for (index, entry) in ducked {
            match streams.iter().find(|s| s.index == index) {
                Some(stream) if same(&stream.volume, &entry.ducked) => {
                    changes.push(Change {
                        index,
                        volume: fit(&entry.saved, stream.volume.len()),
                    });
                    self.restoring.push((index, entry));
                }
                Some(_) => {}
                // It ended since; its app's next stream is restored.
                None => self.keep_pending(entry),
            }
        }
        self.factor = None;
        self.save();
        changes
    }

    /// The audio server made the last changes, apart from those of the
    /// streams in `failed`, such as one that ended meanwhile. A restore that
    /// failed waits for the app's next stream, as after a crash. A stream
    /// whose lowering failed kept its volume, so it no longer counts as
    /// lowered; the session tries it again.
    pub fn confirm(&mut self, failed: &[u32]) {
        let lowered = self.ducked.len();
        self.ducked.retain(|(index, _)| !failed.contains(index));
        if self.restoring.is_empty() && self.ducked.len() == lowered {
            return;
        }
        for (index, entry) in std::mem::take(&mut self.restoring) {
            if failed.contains(&index) {
                self.keep_pending(entry);
            }
        }
        self.save();
    }

    /// Ducking stopped without the audio server, as when the connection to
    /// it was lost. What was lowered, or was being restored, waits for the
    /// app's next stream.
    pub fn abandon(&mut self) {
        let left = std::mem::take(&mut self.ducked)
            .into_iter()
            .chain(std::mem::take(&mut self.restoring));
        for (_, entry) in left {
            self.keep_pending(entry);
        }
        self.factor = None;
        self.save();
    }

    fn keep_pending(&mut self, entry: Entry) {
        if !self.pending.contains(&entry) {
            self.pending.push(entry);
        }
    }

    /// Lowers `streams`. One that still has an earlier run's lowered volume
    /// is lowered from its saved volume, not twice.
    fn recover_and_lower(&mut self, streams: &[Stream], settling: &[String]) -> Vec<Change> {
        let restored = self.recover_except(streams, settling);
        let from: Vec<Stream> = streams
            .iter()
            .map(
                |stream| match restored.iter().find(|c| c.index == stream.index) {
                    Some(change) => Stream {
                        volume: change.volume.clone(),
                        ..stream.clone()
                    },
                    None => stream.clone(),
                },
            )
            .collect();
        let mut changes = self.lower(&from);
        for change in restored {
            if !changes.iter().any(|c| c.index == change.index) {
                changes.push(change);
            }
        }
        // A stream that has the volume already needs no change.
        changes.retain(|change| {
            !streams
                .iter()
                .any(|s| s.index == change.index && s.volume == change.volume)
        });
        changes
    }

    fn lower(&mut self, streams: &[Stream]) -> Vec<Change> {
        let Some(factor) = self.factor else {
            return Vec::new();
        };
        let mut lowered = Vec::new();
        for stream in streams {
            if self.ducked.iter().any(|(i, _)| *i == stream.index) {
                continue;
            }
            // An app that starts a new stream during the recording gets the
            // volume already lowered for it.
            if let Some(earlier) = self
                .ducked
                .iter()
                .map(|(_, e)| e)
                .find(|e| e.key == stream.key && same(&stream.volume, &e.ducked))
                .cloned()
            {
                self.ducked.push((stream.index, earlier));
                continue;
            }
            let ducked: Vec<u32> = stream
                .volume
                .iter()
                .map(|v| (f64::from(*v) * factor).round() as u32)
                .collect();
            if same(&stream.volume, &ducked) {
                continue;
            }
            let entry = Entry {
                key: stream.key.clone(),
                saved: stream.volume.clone(),
                ducked,
            };
            lowered.push((stream.index, entry));
        }
        if lowered.is_empty() {
            return Vec::new();
        }
        self.ducked.extend(lowered.iter().cloned());
        // Without a journal entry a crash would leave the app lowered, so
        // nothing is lowered at all.
        if !self.save() {
            self.ducked
                .retain(|(i, _)| !lowered.iter().any(|(l, _)| l == i));
            return Vec::new();
        }
        lowered
            .into_iter()
            .map(|(index, entry)| Change {
                index,
                volume: entry.ducked,
            })
            .collect()
    }

    /// Writes what is still to restore. A stream of an app with two streams
    /// shares one entry, which is written once.
    fn save(&mut self) -> bool {
        let mut entries = self.pending.clone();
        for (_, entry) in self.ducked.iter().chain(&self.restoring) {
            if !entries.contains(entry) {
                entries.push(entry.clone());
            }
        }
        (self.save)(&entries)
    }
}

/// Whether two volumes are the same, for streams that may have a different
/// number of channels than when they were saved.
fn same(a: &[u32], b: &[u32]) -> bool {
    let near = |x: u32, y: u32| x.abs_diff(y) <= TOLERANCE;
    if a.len() == b.len() {
        a.iter().zip(b).all(|(x, y)| near(*x, *y))
    } else {
        near(loudest(a), loudest(b))
    }
}

fn audible(stream: &Stream) -> bool {
    loudest(&stream.volume) > 0
}

fn loudest(volume: &[u32]) -> u32 {
    volume.iter().copied().max().unwrap_or(0)
}

/// `volume` for a stream with `channels` channels.
fn fit(volume: &[u32], channels: usize) -> Vec<u32> {
    if volume.len() == channels {
        volume.to_vec()
    } else {
        vec![loudest(volume); channels]
    }
}

/// Reads the journal. A broken one is set aside for a look at what was
/// lowered, as the next save would replace it.
pub fn load_journal(path: &Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let parsed = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .as_array()
                .map(|items| items.iter().map(entry).collect())
        })
        .and_then(|entries: Vec<Option<Entry>>| entries.into_iter().collect::<Option<Vec<_>>>());
    parsed.unwrap_or_else(|| {
        eprintln!(
            "typewhisper: the ducking journal {} is broken",
            path.display()
        );
        let _ = std::fs::rename(path, path.with_extension("json.corrupt"));
        Vec::new()
    })
}

fn entry(value: &Value) -> Option<Entry> {
    let volume = |name: &str| -> Option<Vec<u32>> {
        value
            .get(name)?
            .as_array()?
            .iter()
            .map(|v| v.as_u64().and_then(|v| u32::try_from(v).ok()))
            .collect()
    };
    Some(Entry {
        key: value.get("key")?.as_str()?.to_owned(),
        saved: volume("saved")?,
        ducked: volume("ducked")?,
    })
}

/// Writes the journal for the user alone, or removes it when nothing is
/// left to restore.
pub fn save_journal(path: &Path, entries: &[Entry]) -> bool {
    let written = if entries.is_empty() {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    } else {
        let list: Vec<Value> = entries
            .iter()
            .map(|e| json!({"key": e.key, "saved": e.saved, "ducked": e.ducked}))
            .collect();
        crate::files::write_private(path, Value::Array(list).to_string().as_bytes())
    };
    if let Err(error) = &written {
        eprintln!("typewhisper: writing the ducking journal: {error}");
    }
    written.is_ok()
}

enum Command {
    Duck(f64),
    Restore(Option<mpsc::Sender<()>>),
}

/// Lowers and restores the other apps' volumes on a thread of its own, which
/// talks to the audio server only while it has something to do.
pub struct Ducker {
    commands: mpsc::Sender<Command>,
}

impl Ducker {
    /// Starts the thread and restores what a run that ended while ducked
    /// left lowered, as far as those apps play now. Without a `journal`
    /// nothing is lowered, as a crash would leave it lowered.
    pub fn start(journal: Option<PathBuf>) -> Self {
        let (commands, received) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tw-ducking".into())
            .spawn(move || serve(journal.as_deref(), &received));
        if let Err(error) = spawned {
            eprintln!("typewhisper: ducking cannot start: {error}");
        }
        Self { commands }
    }

    /// Lowers the other apps' streams to `factor` of their volume.
    pub fn duck(&self, factor: f64) {
        let _ = self.commands.send(Command::Duck(factor));
    }

    pub fn restore(&self) {
        let _ = self.commands.send(Command::Restore(None));
    }

    /// Restores and waits for it at most `timeout`, for when the app quits.
    pub fn restore_now(&self, timeout: Duration) {
        let (done, wait) = mpsc::channel();
        if self.commands.send(Command::Restore(Some(done))).is_ok() {
            let _ = wait.recv_timeout(timeout);
        }
    }
}

/// Whether the audio server lets the app change other apps' volumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// PipeWire lets a Flatpak app change only its own streams, unless the
    /// app may use all devices (`--device=all`). Other apps' volumes, and
    /// the output's, then answer "Access denied", so ducking can do nothing.
    OwnStreamsOnly,
}

/// Asks the audio server how it treats the app's connection. It waits for
/// the answer, so it does not belong on the GTK thread.
pub fn access() -> Result<Access, String> {
    let (access, category) = Server::connect()?.own_client()?;
    Ok(access_of(access.as_deref(), category.as_deref()))
}

/// PipeWire's PulseAudio server marks the connection of a Flatpak app with
/// `pipewire.access=flatpak`, and with `media.category=Manager` when the
/// app may use all devices. WirePlumber lets the first read other apps'
/// streams but not change them, and the second do everything. PulseAudio
/// itself marks nothing and refuses nothing.
fn access_of(access: Option<&str>, category: Option<&str>) -> Access {
    if access == Some("flatpak") && category != Some("Manager") {
        Access::OwnStreamsOnly
    } else {
        Access::Allowed
    }
}

/// What a session asks of the audio server, so that tests can stand in for
/// it.
trait Audio {
    /// The streams of other apps whose volume can be set.
    fn streams(&mut self) -> Result<Vec<Stream>, String>;
    /// What the server says of the stream `index`.
    fn stream(&mut self, index: u32) -> Result<Lookup, String>;
    /// Sets the volumes and returns the streams that refused them, such as
    /// one that ended meanwhile.
    fn apply(&mut self, changes: &[Change]) -> Result<Vec<u32>, String>;
    /// Waits at most `timeout` for news and returns the streams that came,
    /// changed or went since the last call.
    fn events(&mut self, timeout: Duration) -> Result<Vec<(Operation, u32)>, String>;
}

/// How long a session waits for what.
struct Timing {
    step: Duration,
    settle: Duration,
    watch: Duration,
}

const TIMING: Timing = Timing {
    step: SESSION_STEP,
    settle: SETTLE,
    watch: RECOVERY_WATCH,
};

fn serve(journal: Option<&Path>, commands: &mpsc::Receiver<Command>) {
    let mut ducking = match journal {
        Some(journal) => {
            let path = journal.to_owned();
            Ducking::new(
                load_journal(journal),
                Box::new(move |entries| save_journal(&path, entries)),
            )
        }
        // No journal can be written, so nothing is lowered.
        None => Ducking::new(Vec::new(), Box::new(|_: &[Entry]| false)),
    };
    serve_with(&mut ducking, commands, &mut Server::connect, &TIMING);
}

/// Follows the commands until the sender is gone, with a session on a new
/// connection from `connect` whenever there is something to do: at the
/// start and at a restore while volumes wait to be restored, as after a
/// lost connection, and at each recording.
fn serve_with<A: Audio>(
    ducking: &mut Ducking,
    commands: &mpsc::Receiver<Command>,
    connect: &mut impl FnMut() -> Result<A, String>,
    timing: &Timing,
) {
    if ducking.has_pending()
        && let Some(mut audio) = open(connect)
    {
        session(&mut audio, ducking, None, commands, timing, None);
    }
    while let Ok(command) = commands.recv() {
        match command {
            Command::Duck(factor) => {
                if let Some(mut audio) = open(connect) {
                    session(&mut audio, ducking, Some(factor), commands, timing, None);
                }
            }
            Command::Restore(mut done) => {
                if ducking.has_pending()
                    && let Some(mut audio) = open(connect)
                {
                    session(&mut audio, ducking, None, commands, timing, done.take());
                }
                acknowledge(done);
            }
        }
    }
}

fn open<A>(connect: &mut impl FnMut() -> Result<A, String>) -> Option<A> {
    connect()
        .inspect_err(|error| eprintln!("typewhisper: audio ducking: {error}"))
        .ok()
}

fn acknowledge(done: Option<mpsc::Sender<()>>) {
    if let Some(done) = done {
        let _ = done.send(());
    }
}

/// How often a stream may refuse its new volume before the session stops
/// trying.
const MAX_REFUSALS: u32 = 3;

/// What a session knows of the streams.
#[derive(Default)]
struct Follow {
    /// The streams whose state is known; any other that changes is new.
    seen: HashSet<u32>,
    /// New streams, until their volume has stayed the same for a moment.
    settling: HashMap<u32, Instant>,
    /// How often each stream refused its new volume.
    refusals: HashMap<u32, u32>,
}

impl Follow {
    /// Takes in a listing and returns its audible streams, which become
    /// known. A stream at volume 0 may still be opening, as PipeWire reports
    /// a new stream at 0 first, so it waits like a new one before it counts.
    fn listed(&mut self, streams: Vec<Stream>, timing: &Timing) -> Vec<Stream> {
        let (loud, silent): (Vec<Stream>, Vec<Stream>) = streams.into_iter().partition(audible);
        self.seen.clear();
        self.seen.extend(loud.iter().map(|s| s.index));
        for stream in silent {
            self.wait(stream.index, timing);
        }
        loud
    }

    fn wait(&mut self, index: u32, timing: &Timing) {
        self.settling.insert(index, Instant::now() + timing.settle);
    }

    /// The streams that have settled, which no longer wait.
    fn settled(&mut self) -> Vec<u32> {
        let now = Instant::now();
        let settled: Vec<u32> = self
            .settling
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(index, _)| *index)
            .collect();
        for index in &settled {
            self.settling.remove(index);
        }
        settled
    }

    /// Streams that refused their new volume are looked at again once they
    /// have settled, a few times, so that one that stays is lowered or
    /// restored after all.
    fn refused(&mut self, failed: &[u32], timing: &Timing) {
        for &index in failed {
            let refusals = self.refusals.entry(index).or_default();
            *refusals += 1;
            if *refusals <= MAX_REFUSALS {
                self.seen.remove(&index);
                self.wait(index, timing);
            }
        }
    }

    fn removed(&mut self, index: u32) {
        self.seen.remove(&index);
        self.settling.remove(&index);
        self.refusals.remove(&index);
    }
}

/// Talks to the audio server while there is something to do. With a
/// `factor` it lowers the streams, follows the ones that come and go, and
/// restores them at the command. Then, or from the start without a factor,
/// it watches for `timing.watch` while the journal holds volumes that an
/// app's next stream brings back, and restores those streams. A recording
/// that starts meanwhile lowers the streams again in the same session.
/// `done` hears when the first restore or lowering is through.
fn session(
    audio: &mut impl Audio,
    ducking: &mut Ducking,
    factor: Option<f64>,
    commands: &mpsc::Receiver<Command>,
    timing: &Timing,
    done: Option<mpsc::Sender<()>>,
) {
    let mut follow = Follow::default();
    let mut watch_until = None;
    let started = match factor {
        Some(factor) => lower(audio, ducking, factor, &mut follow, timing),
        None => {
            let listed = audio.streams().map(|s| follow.listed(s, timing));
            let changes = listed.map(|s| ducking.recover(&s));
            watch_until = Some(Instant::now() + timing.watch);
            apply(audio, ducking, changes, &mut follow, timing)
        }
    };
    acknowledge(done);
    if !started {
        return;
    }
    loop {
        match commands.try_recv() {
            Ok(Command::Restore(done)) => {
                if ducking.is_ducked() {
                    let restored = audio.streams().map(|s| ducking.restore(&s));
                    let made = apply(audio, ducking, restored, &mut follow, timing);
                    acknowledge(done);
                    if !made {
                        return;
                    }
                    watch_until = Some(Instant::now() + timing.watch);
                } else {
                    acknowledge(done);
                }
            }
            Ok(Command::Duck(factor)) => {
                if !ducking.is_ducked() {
                    if !lower(audio, ducking, factor, &mut follow, timing) {
                        return;
                    }
                    watch_until = None;
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            // The app is gone without restoring; the journal remains.
            Err(mpsc::TryRecvError::Disconnected) => return,
        }
        if let Some(until) = watch_until
            && (!ducking.has_pending() || Instant::now() >= until)
        {
            return;
        }
        let followed = audio.events(timing.step).and_then(|happened| {
            for (operation, index) in happened {
                if operation == Operation::Removed {
                    follow.removed(index);
                    ducking.removed(index);
                } else if !follow.seen.contains(&index) {
                    follow.wait(index, timing);
                }
            }
            let mut found = Vec::new();
            for index in follow.settled() {
                match audio.stream(index)? {
                    // A stream at volume 0 needs no ducking; it counts once
                    // a change makes it audible. One that an app opened at
                    // the volume 0 of a muting recording gets its volume back.
                    Lookup::Missing => {}
                    Lookup::Found(stream) if !audible(&stream) && !ducking.expects(&stream) => {}
                    Lookup::Skipped => {
                        follow.seen.insert(index);
                    }
                    Lookup::Found(stream) => {
                        follow.seen.insert(index);
                        found.push(stream);
                    }
                }
            }
            if found.is_empty() {
                return Ok(());
            }
            // The apps with another stream that still settles keep their
            // entries for it.
            let mut waiting = Vec::new();
            let still: Vec<u32> = follow.settling.keys().copied().collect();
            for index in still {
                if let Lookup::Found(stream) = audio.stream(index)? {
                    waiting.push(stream.key);
                }
            }
            let changes = if ducking.is_ducked() {
                ducking.add_all(&found, &waiting)
            } else {
                ducking.recover_except(&found, &waiting)
            };
            let failed = audio.apply(&changes)?;
            ducking.confirm(&failed);
            follow.refused(&failed, timing);
            Ok(())
        });
        if let Err(error) = followed {
            ducking.abandon();
            return report(Err::<(), _>(error));
        }
    }
}

/// Lowers the streams to `factor`. False after an error, which ends the
/// session.
fn lower(
    audio: &mut impl Audio,
    ducking: &mut Ducking,
    factor: f64,
    follow: &mut Follow,
    timing: &Timing,
) -> bool {
    let listed = audio.streams().map(|s| follow.listed(s, timing));
    let lowered = listed.map(|s| ducking.duck(factor, &s));
    apply(audio, ducking, lowered, follow, timing)
}

/// Asks the server for the `changes` and takes in what became of them:
/// the streams that refused them are tried again, and an error, which ends
/// the connection, leaves what was lowered to the journal. False after an
/// error.
fn apply(
    audio: &mut impl Audio,
    ducking: &mut Ducking,
    changes: Result<Vec<Change>, String>,
    follow: &mut Follow,
    timing: &Timing,
) -> bool {
    match changes.and_then(|c| audio.apply(&c)) {
        Ok(failed) => {
            ducking.confirm(&failed);
            follow.refused(&failed, timing);
            true
        }
        Err(error) => {
            ducking.abandon();
            report(Err::<(), _>(error));
            false
        }
    }
}

fn report<T>(result: Result<T, String>) {
    if let Err(error) = result {
        eprintln!("typewhisper: audio ducking: {error}");
    }
}

/// What the audio server says of one stream.
enum Lookup {
    /// It is not there, or not yet.
    Missing,
    /// TypeWhisper's own, or one whose volume cannot be set.
    Skipped,
    Found(Stream),
}

/// A connection to the audio server whose calls wait for their answer.
/// The context comes first, so that it is freed before the main loop it
/// uses.
struct Server {
    context: Context,
    mainloop: Mainloop,
    /// The streams that came, changed or went, since the last look.
    events: Rc<RefCell<Vec<(Operation, u32)>>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

impl Server {
    fn connect() -> Result<Self, String> {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        // The other connections in the app take turns with this one.
        let turn = crate::pulse::connecting(&|| Instant::now() <= deadline)
            .ok_or("no turn to connect to the audio server")?;
        let mut mainloop = Mainloop::new().ok_or("no main loop")?;
        let mut context = Context::new(&mainloop, "TypeWhisper").ok_or("no context")?;
        context
            .connect(None, FlagSet::NOAUTOSPAWN, None)
            .map_err(|e| format!("{e}"))?;
        loop {
            match context.get_state() {
                State::Ready => break,
                State::Failed | State::Terminated => {
                    return Err("no connection to the audio server".into());
                }
                _ => {}
            }
            if Instant::now() > deadline {
                return Err("the audio server did not answer in time".into());
            }
            run(&mut mainloop, SESSION_STEP)?;
        }
        drop(turn);
        let events = Rc::new(RefCell::new(Vec::new()));
        let heard = Rc::clone(&events);
        context.set_subscribe_callback(Some(Box::new(move |facility, operation, index| {
            if let (Some(Facility::SinkInput), Some(operation)) = (facility, operation) {
                heard.borrow_mut().push((operation, index));
            }
        })));
        context.subscribe(InterestMaskSet::SINK_INPUT, |_| {});
        Ok(Self {
            context,
            mainloop,
            events,
        })
    }

    /// Runs the main loop for what is due, waiting at most `timeout`.
    fn step(&mut self, timeout: Duration) -> Result<(), String> {
        run(&mut self.mainloop, timeout)?;
        match self.context.get_state() {
            State::Ready => Ok(()),
            _ => Err("the connection to the audio server ended".into()),
        }
    }

    /// Runs the main loop until `done`.
    fn wait(&mut self, done: impl Fn() -> bool) -> Result<(), String> {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        while !done() {
            if Instant::now() > deadline {
                return Err("the audio server did not answer in time".into());
            }
            self.step(SESSION_STEP)?;
        }
        Ok(())
    }

    /// How PipeWire marks this connection: its `pipewire.access` and
    /// `media.category`, which PulseAudio does not have.
    fn own_client(&mut self) -> Result<(Option<String>, Option<String>), String> {
        let index = self
            .context
            .get_index()
            .ok_or("the audio server gave the connection no index")?;
        let found = Rc::new(RefCell::new((None, false)));
        let collect = Rc::clone(&found);
        let operation = self
            .context
            .introspect()
            .get_client_info(index, move |result| {
                let mut found = collect.borrow_mut();
                match result {
                    ListResult::Item(info) => {
                        let property = |key: &str| info.proplist.get_str(key);
                        found.0 = Some((property("pipewire.access"), property("media.category")));
                    }
                    ListResult::End | ListResult::Error => found.1 = true,
                }
            });
        self.wait(|| operation.get_state() != OperationState::Running || found.borrow().1)?;
        found
            .borrow_mut()
            .0
            .take()
            .ok_or_else(|| "the audio server did not describe the connection".into())
    }
}

impl Audio for Server {
    fn streams(&mut self) -> Result<Vec<Stream>, String> {
        let listed = Rc::new(RefCell::new((Vec::new(), None::<bool>)));
        let collect = Rc::clone(&listed);
        let operation = self
            .context
            .introspect()
            .get_sink_input_info_list(move |result| {
                let mut listed = collect.borrow_mut();
                match result {
                    ListResult::Item(info) => listed.0.extend(stream(info)),
                    ListResult::End => listed.1 = Some(true),
                    ListResult::Error => listed.1 = Some(false),
                }
            });
        self.wait(|| {
            operation.get_state() != OperationState::Running || listed.borrow().1.is_some()
        })?;
        let (streams, complete) = listed.replace((Vec::new(), None));
        // A partial list would leave streams lowered.
        match complete {
            Some(true) => Ok(streams),
            _ => Err("the streams could not be listed".into()),
        }
    }

    fn stream(&mut self, index: u32) -> Result<Lookup, String> {
        let found = Rc::new(RefCell::new((Lookup::Missing, false)));
        let collect = Rc::clone(&found);
        let operation = self
            .context
            .introspect()
            .get_sink_input_info(index, move |result| {
                let mut found = collect.borrow_mut();
                match result {
                    ListResult::Item(info) => {
                        found.0 = stream(info).map_or(Lookup::Skipped, Lookup::Found);
                    }
                    ListResult::End | ListResult::Error => found.1 = true,
                }
            });
        self.wait(|| operation.get_state() != OperationState::Running || found.borrow().1)?;
        // A stream that ended at once is no error.
        Ok(std::mem::replace(
            &mut found.borrow_mut().0,
            Lookup::Missing,
        ))
    }

    fn apply(&mut self, changes: &[Change]) -> Result<Vec<u32>, String> {
        let done = Rc::new(RefCell::new(Vec::new()));
        let mut operations = Vec::new();
        let mut failed = Vec::new();
        for change in changes {
            let mut volume = ChannelVolumes::default();
            let channels = u8::try_from(change.volume.len()).unwrap_or(0);
            volume.set_len(channels);
            for (channel, value) in volume.get_mut().iter_mut().zip(&change.volume) {
                *channel = Volume(*value);
            }
            if !volume.is_valid() {
                failed.push(change.index);
                continue;
            }
            let (index, answered) = (change.index, Rc::clone(&done));
            operations.push(self.context.introspect().set_sink_input_volume(
                index,
                &volume,
                Some(Box::new(move |made| {
                    answered.borrow_mut().push((index, made))
                })),
            ));
        }
        self.wait(|| {
            operations
                .iter()
                .all(|o| o.get_state() != OperationState::Running)
        })?;
        let made = done.borrow();
        let refused: Vec<u32> = changes
            .iter()
            .map(|c| c.index)
            .filter(|i| !failed.contains(i) && !made.contains(&(*i, true)))
            .collect();
        failed.extend(refused);
        Ok(failed)
    }

    fn events(&mut self, timeout: Duration) -> Result<Vec<(Operation, u32)>, String> {
        self.step(timeout)?;
        Ok(self.events.borrow_mut().drain(..).collect())
    }
}

fn run(mainloop: &mut Mainloop, timeout: Duration) -> Result<(), String> {
    let timeout = MicroSeconds(timeout.as_micros() as u64);
    mainloop
        .prepare(Some(timeout))
        .map_err(|e| format!("{e}"))?;
    mainloop.poll().map_err(|e| format!("{e}"))?;
    mainloop.dispatch().map_err(|e| format!("{e}"))?;
    Ok(())
}

/// The stream as ducking sees it, or `None` for TypeWhisper's own sounds
/// and streams whose volume cannot be set.
fn stream(info: &SinkInputInfo) -> Option<Stream> {
    if !info.has_volume || !info.volume_writable {
        return None;
    }
    let property = |key: &str| info.proplist.get_str(key).filter(|v| !v.is_empty());
    if property(STREAM_MARKER).is_some() {
        return None;
    }
    let key = restore_key(
        property("module-stream-restore.id"),
        property(properties::MEDIA_ROLE),
        property(properties::APPLICATION_ID),
        property(properties::APPLICATION_NAME),
        property(properties::MEDIA_NAME),
    )?;
    Some(Stream {
        index: info.index,
        key,
        volume: info.volume.get().iter().map(|v| v.0).collect(),
    })
}

/// The name the audio server remembers a stream's volume under. PipeWire
/// reports it; PulseAudio's own rule, which WirePlumber follows, gives it
/// otherwise.
fn restore_key(
    reported: Option<String>,
    role: Option<String>,
    app_id: Option<String>,
    app_name: Option<String>,
    media_name: Option<String>,
) -> Option<String> {
    reported
        .or_else(|| role.map(|r| format!("sink-input-by-media-role:{r}")))
        .or_else(|| app_id.map(|a| format!("sink-input-by-application-id:{a}")))
        .or_else(|| app_name.map(|a| format!("sink-input-by-application-name:{a}")))
        .or_else(|| media_name.map(|m| format!("sink-input-by-media-name:{m}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const FULL: u32 = NORMAL;
    const HALF: u32 = NORMAL / 2;

    fn stream(index: u32, key: &str, volume: &[u32]) -> Stream {
        Stream {
            index,
            key: key.to_owned(),
            volume: volume.to_vec(),
        }
    }

    type Journal = Arc<Mutex<Vec<Entry>>>;

    /// Ducking with a journal in memory; the flag makes writing it fail.
    fn ducking(previous: Vec<Entry>) -> (Ducking, Journal, Arc<Mutex<bool>>) {
        let journal = Arc::new(Mutex::new(previous.clone()));
        let fails = Arc::new(Mutex::new(false));
        let (written, failing) = (Arc::clone(&journal), Arc::clone(&fails));
        let save = Box::new(move |entries: &[Entry]| {
            if *failing.lock().unwrap() {
                return false;
            }
            *written.lock().unwrap() = entries.to_vec();
            true
        });
        (Ducking::new(previous, save), journal, fails)
    }

    fn change(index: u32, volume: &[u32]) -> Change {
        Change {
            index,
            volume: volume.to_vec(),
        }
    }

    #[test]
    fn lowers_and_restores_each_stream_exactly() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        let streams = [
            stream(1, "music", &[FULL, HALF]),
            stream(2, "video", &[HALF]),
        ];
        let lowered = ducking.duck(0.2, &streams);
        assert_eq!(lowered, [change(1, &[13107, 6554]), change(2, &[6554])]);
        // Written before the volumes are set.
        assert_eq!(journal.lock().unwrap().len(), 2);

        let now = [
            stream(1, "music", &[13107, 6554]),
            stream(2, "video", &[6554]),
        ];
        let restored = ducking.restore(&now);
        assert_eq!(restored, [change(1, &[FULL, HALF]), change(2, &[HALF])]);
        assert!(!ducking.is_ducked());
        // Kept until the server has made the changes.
        assert_eq!(journal.lock().unwrap().len(), 2);
        ducking.confirm(&[]);
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn keeps_a_volume_the_user_changed_while_ducked() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        ducking.duck(0.5, &[stream(1, "music", &[FULL])]);
        assert_eq!(ducking.restore(&[stream(1, "music", &[FULL / 4])]), []);
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn lowers_streams_that_start_during_the_recording() {
        let (mut ducking, _, _) = ducking(Vec::new());
        assert_eq!(ducking.add(&stream(5, "late", &[FULL])), []);
        ducking.duck(0.5, &[]);
        assert_eq!(
            ducking.add(&stream(5, "late", &[FULL])),
            [change(5, &[HALF])]
        );
        // Heard twice, lowered once.
        assert_eq!(ducking.add(&stream(5, "late", &[HALF])), []);
        assert_eq!(
            ducking.restore(&[stream(5, "late", &[HALF])]),
            [change(5, &[FULL])]
        );
    }

    #[test]
    fn an_app_that_starts_a_new_stream_keeps_its_lowered_volume() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        ducking.duck(0.5, &[stream(1, "player", &[FULL])]);
        ducking.removed(1);
        // The server gives the new stream the lowered volume it remembers.
        assert_eq!(ducking.add(&stream(2, "player", &[HALF])), []);
        ducking.confirm(&[]);
        assert_eq!(journal.lock().unwrap().len(), 1);
        assert_eq!(
            ducking.restore(&[stream(2, "player", &[HALF])]),
            [change(2, &[FULL])]
        );
        ducking.confirm(&[]);
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stream_that_ended_is_restored_when_its_app_plays_again() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        ducking.duck(0.5, &[stream(1, "notification", &[FULL])]);
        ducking.removed(1);
        assert_eq!(ducking.restore(&[]), []);
        assert_eq!(journal.lock().unwrap().len(), 1);
        // The next recording finds the app again, at the lowered volume, and
        // keeps it there instead of lowering it twice.
        let again = [stream(9, "notification", &[HALF])];
        assert_eq!(ducking.duck(0.5, &again), []);
        ducking.confirm(&[]);
        assert_eq!(journal.lock().unwrap()[0].saved, [FULL]);
        assert_eq!(ducking.restore(&again), [change(9, &[FULL])]);
        ducking.confirm(&[]);
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn restores_after_a_crash_on_the_next_start() {
        let left = vec![Entry {
            key: "music".into(),
            saved: vec![FULL, FULL],
            ducked: vec![HALF, HALF],
        }];
        let (mut ducking, journal, _) = ducking(left.clone());
        // Not playing yet: the entry stays.
        assert_eq!(ducking.recover(&[stream(3, "other", &[HALF])]), []);
        assert_eq!(*journal.lock().unwrap(), left);
        // Playing at the lowered volume: restored, and once the server made
        // the change, the journal is empty.
        let streams = [
            stream(4, "music", &[HALF, HALF]),
            stream(5, "music", &[FULL / 4]),
        ];
        assert_eq!(ducking.recover(&streams), [change(4, &[FULL, FULL])]);
        assert_eq!(*journal.lock().unwrap(), left);
        ducking.confirm(&[]);
        assert!(journal.lock().unwrap().is_empty());
        assert!(!ducking.has_pending());
    }

    #[test]
    fn a_restore_the_server_refused_waits_for_the_next_start() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        let streams = [stream(1, "music", &[FULL]), stream(2, "video", &[FULL])];
        ducking.duck(0.5, &streams);
        let lowered = [stream(1, "music", &[HALF]), stream(2, "video", &[HALF])];
        assert_eq!(ducking.restore(&lowered).len(), 2);
        ducking.confirm(&[2]);
        let left = journal.lock().unwrap().clone();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].key, "video");

        // The next start restores it.
        let (mut next, journal, _) = self::ducking(left);
        assert_eq!(
            next.recover(&[stream(7, "video", &[HALF])]),
            [change(7, &[FULL])]
        );
        next.confirm(&[]);
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_crash_or_lost_connection_while_restoring_keeps_the_journal() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        ducking.duck(0.5, &[stream(1, "music", &[FULL])]);
        ducking.restore(&[stream(1, "music", &[HALF])]);
        // What a crash right now leaves on disk.
        let on_disk = journal.lock().unwrap().clone();
        assert_eq!(on_disk.len(), 1);
        ducking.abandon();
        assert_eq!(*journal.lock().unwrap(), on_disk);

        // The server never made the change; the next start does.
        let (mut next, _, _) = self::ducking(on_disk);
        assert_eq!(
            next.recover(&[stream(3, "music", &[HALF])]),
            [change(3, &[FULL])]
        );
    }

    #[test]
    fn a_recovery_the_server_refused_is_tried_again() {
        let left = vec![Entry {
            key: "music".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let (mut ducking, journal, _) = ducking(left.clone());
        assert_eq!(ducking.recover(&[stream(4, "music", &[HALF])]).len(), 1);
        ducking.confirm(&[4]);
        assert_eq!(*journal.lock().unwrap(), left);
        assert!(ducking.has_pending());
    }

    #[test]
    fn lowering_again_keeps_the_last_lowered_volume_until_the_server_made_it() {
        // An earlier run left the player at 50% of its 100%.
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let (mut ducking, journal, _) = ducking(left);
        let streams = [stream(1, "player", &[HALF])];
        assert_eq!(ducking.duck(0.2, &streams), [change(1, &[13107])]);
        // A crash before the server lowered it leaves both volumes, so the
        // next start finds the stream at 50% as well as at 20%.
        let on_disk = journal.lock().unwrap().clone();
        assert_eq!(on_disk.len(), 2);
        for volume in [HALF, 13107] {
            let (mut next, _, _) = self::ducking(on_disk.clone());
            assert_eq!(
                next.recover(&[stream(5, "player", &[volume])]),
                [change(5, &[FULL])]
            );
        }
        ducking.confirm(&[]);
        assert_eq!(
            *journal.lock().unwrap(),
            [Entry {
                key: "player".into(),
                saved: vec![FULL],
                ducked: vec![13107],
            }]
        );
    }

    /// An audio server in memory, shared with the test.
    #[derive(Clone, Default)]
    struct FakeAudio(Arc<Mutex<FakeServer>>);

    #[derive(Default)]
    struct FakeServer {
        streams: Vec<Stream>,
        events: Vec<(Operation, u32)>,
        /// How many of the next volume changes each stream refuses.
        refusals: HashMap<u32, u32>,
        /// The connection ends at the next look for news.
        lost: bool,
    }

    impl FakeAudio {
        /// An app opens a stream, at once at its volume.
        fn play(&self, stream: Stream) {
            let mut state = self.0.lock().unwrap();
            state.events.push((Operation::New, stream.index));
            state.streams.push(stream);
        }

        /// The server applies a stream's volume, as PipeWire does a moment
        /// after it reported the stream at volume 0.
        fn set(&self, index: u32, volume: &[u32]) {
            let mut state = self.0.lock().unwrap();
            for stream in state.streams.iter_mut().filter(|s| s.index == index) {
                stream.volume = volume.to_vec();
            }
            state.events.push((Operation::Changed, index));
        }

        fn stop(&self, index: u32) {
            let mut state = self.0.lock().unwrap();
            state.streams.retain(|s| s.index != index);
            state.events.push((Operation::Removed, index));
        }

        fn volume(&self, index: u32) -> Option<Vec<u32>> {
            let state = self.0.lock().unwrap();
            state
                .streams
                .iter()
                .find(|s| s.index == index)
                .map(|s| s.volume.clone())
        }
    }

    impl Audio for FakeAudio {
        fn streams(&mut self) -> Result<Vec<Stream>, String> {
            Ok(self.0.lock().unwrap().streams.clone())
        }

        fn stream(&mut self, index: u32) -> Result<Lookup, String> {
            let state = self.0.lock().unwrap();
            let found = state.streams.iter().find(|s| s.index == index).cloned();
            Ok(found.map_or(Lookup::Missing, Lookup::Found))
        }

        fn apply(&mut self, changes: &[Change]) -> Result<Vec<u32>, String> {
            let mut state = self.0.lock().unwrap();
            let mut failed = Vec::new();
            for change in changes {
                if let Some(left) = state.refusals.get_mut(&change.index)
                    && *left > 0
                {
                    *left -= 1;
                    failed.push(change.index);
                    continue;
                }
                match state.streams.iter_mut().find(|s| s.index == change.index) {
                    Some(stream) => stream.volume = change.volume.clone(),
                    None => failed.push(change.index),
                }
            }
            for change in changes {
                state.events.push((Operation::Changed, change.index));
            }
            Ok(failed)
        }

        fn events(&mut self, timeout: Duration) -> Result<Vec<(Operation, u32)>, String> {
            std::thread::sleep(timeout);
            let mut state = self.0.lock().unwrap();
            if std::mem::take(&mut state.lost) {
                return Err("the connection ended".into());
            }
            Ok(std::mem::take(&mut state.events))
        }
    }

    const FAST: Timing = Timing {
        step: Duration::from_millis(5),
        settle: Duration::from_millis(20),
        watch: Duration::from_millis(400),
    };

    /// Runs a session on its own thread; the receiver hears when it ended.
    fn run_session(
        audio: &FakeAudio,
        mut ducking: Ducking,
        factor: Option<f64>,
    ) -> (mpsc::Sender<Command>, mpsc::Receiver<Ducking>) {
        let (send, commands) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        let mut audio = audio.clone();
        std::thread::spawn(move || {
            session(&mut audio, &mut ducking, factor, &commands, &FAST, None);
            let _ = ended.send(ducking);
        });
        (send, end)
    }

    fn eventually(what: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !what() {
            assert!(Instant::now() < deadline, "not in time");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn restore_now(send: &mpsc::Sender<Command>) {
        let (done, wait) = mpsc::channel();
        send.send(Command::Restore(Some(done))).unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn a_stream_that_comes_back_after_the_recording_gets_its_volume() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (ducking, journal, _) = ducking(Vec::new());
        let (send, end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        // The player closes its stream while paused for the recording.
        audio.stop(1);
        std::thread::sleep(Duration::from_millis(30));
        restore_now(&send);
        assert_eq!(journal.lock().unwrap().len(), 1);
        // Resumed after the recording, it plays at the volume the server
        // remembers for it.
        audio.play(stream(2, "player", &[HALF]));
        eventually(|| audio.volume(2) == Some(vec![FULL]));
        // Nothing is left to watch for.
        let ducking = end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!ducking.has_pending());
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stream_that_comes_back_muted_gets_its_volume() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (ducking, journal, _) = ducking(Vec::new());
        // 0% mutes the other apps.
        let (send, end) = run_session(&audio, ducking, Some(0.0));
        eventually(|| audio.volume(1) == Some(vec![0]));
        audio.stop(1);
        std::thread::sleep(Duration::from_millis(30));
        restore_now(&send);
        // Another app's silent stream is left alone.
        audio.play(stream(3, "other", &[0]));
        // The player's next stream starts muted, as the server remembers it.
        audio.play(stream(2, "player", &[0]));
        eventually(|| audio.volume(2) == Some(vec![FULL]));
        end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(audio.volume(3), Some(vec![0]));
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn expects_the_streams_of_lowered_apps_at_their_lowered_volume() {
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![0],
        }];
        let (mut ducking, _, _) = ducking(left);
        assert!(ducking.expects(&stream(1, "player", &[0])));
        assert!(!ducking.expects(&stream(2, "other", &[0])));
        assert!(!ducking.expects(&stream(3, "player", &[HALF])));
        // During a muting recording, another stream of a muted app.
        ducking.duck(0.0, &[stream(4, "radio", &[FULL])]);
        assert!(ducking.expects(&stream(5, "radio", &[0])));
    }

    #[test]
    fn a_start_waits_for_a_stream_that_is_still_opening() {
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let audio = FakeAudio::default();
        // Listed while it opens, before the server applied its volume.
        audio.play(stream(7, "player", &[0, 0]));
        let (ducking, journal, _) = ducking(left);
        let (_send, end) = run_session(&audio, ducking, None);
        std::thread::sleep(Duration::from_millis(10));
        audio.set(7, &[HALF, HALF]);
        eventually(|| audio.volume(7) == Some(vec![FULL, FULL]));
        end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_recording_waits_for_a_stream_that_is_still_opening() {
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let audio = FakeAudio::default();
        audio.play(stream(7, "player", &[0]));
        let (ducking, journal, _) = ducking(left);
        let (send, _end) = run_session(&audio, ducking, Some(0.25));
        std::thread::sleep(Duration::from_millis(10));
        audio.set(7, &[HALF]);
        // Lowered from its saved volume, not from the one an earlier run
        // left.
        eventually(|| audio.volume(7) == Some(vec![FULL / 4]));
        assert_eq!(journal.lock().unwrap()[0].saved, [FULL]);
        restore_now(&send);
        assert_eq!(audio.volume(7), Some(vec![FULL]));
    }

    #[test]
    fn a_stream_that_opens_just_before_the_end_gets_its_volume() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (ducking, journal, _) = ducking(Vec::new());
        let (send, end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        // The player opens a second stream, at the lowered volume the server
        // remembers, and the recording ends before it has settled.
        audio.play(stream(2, "player", &[HALF]));
        restore_now(&send);
        assert_eq!(audio.volume(1), Some(vec![FULL]));
        eventually(|| audio.volume(2) == Some(vec![FULL]));
        end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stream_that_refuses_its_lowering_is_tried_again() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        audio.0.lock().unwrap().refusals.insert(1, 2);
        let (ducking, journal, _) = ducking(Vec::new());
        let (send, _end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        assert_eq!(journal.lock().unwrap().len(), 1);
        restore_now(&send);
        assert_eq!(audio.volume(1), Some(vec![FULL]));
    }

    #[test]
    fn late_streams_of_one_app_all_get_their_volume() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (ducking, journal, _) = ducking(Vec::new());
        let (send, end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        // Two more streams of the player, one a little after the other, at
        // the volume the server remembers, just before the recording ends.
        audio.play(stream(2, "player", &[HALF]));
        std::thread::sleep(Duration::from_millis(12));
        audio.play(stream(3, "player", &[HALF]));
        restore_now(&send);
        eventually(|| audio.volume(2) == Some(vec![FULL]) && audio.volume(3) == Some(vec![FULL]));
        end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_restore_after_a_lost_connection_reconnects() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (mut ducking, journal, _) = ducking(Vec::new());
        let (send, commands) = mpsc::channel();
        let connection = audio.clone();
        let worker = std::thread::spawn(move || {
            let mut connect = || Ok::<_, String>(connection.clone());
            serve_with(&mut ducking, &commands, &mut connect, &FAST);
            ducking
        });
        send.send(Command::Duck(0.5)).unwrap();
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        // The connection ends while ducked.
        audio.0.lock().unwrap().lost = true;
        eventually(|| !audio.0.lock().unwrap().lost);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(audio.volume(1), Some(vec![HALF]));
        // The end of the recording connects again and restores.
        restore_now(&send);
        assert_eq!(audio.volume(1), Some(vec![FULL]));
        drop(send);
        let ducking = worker.join().unwrap();
        assert!(!ducking.has_pending());
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn the_watch_ends_after_its_time_and_keeps_the_journal() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        let (ducking, journal, _) = ducking(Vec::new());
        let (send, end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(1) == Some(vec![HALF]));
        audio.stop(1);
        std::thread::sleep(Duration::from_millis(30));
        let restored = Instant::now();
        restore_now(&send);
        // Another app's stream is not the player's.
        audio.play(stream(3, "other", &[HALF]));
        let ducking = end.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(restored.elapsed() >= FAST.watch);
        assert_eq!(audio.volume(3), Some(vec![HALF]));
        assert!(ducking.has_pending());
        assert_eq!(journal.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_recording_during_the_watch_lowers_again() {
        let audio = FakeAudio::default();
        audio.play(stream(1, "player", &[FULL]));
        audio.play(stream(4, "radio", &[FULL]));
        let (ducking, _, _) = ducking(Vec::new());
        let (send, _end) = run_session(&audio, ducking, Some(0.5));
        eventually(|| audio.volume(4) == Some(vec![HALF]));
        audio.stop(1);
        std::thread::sleep(Duration::from_millis(30));
        restore_now(&send);
        assert_eq!(audio.volume(4), Some(vec![FULL]));
        send.send(Command::Duck(0.25)).unwrap();
        eventually(|| audio.volume(4) == Some(vec![FULL / 4]));
        restore_now(&send);
        assert_eq!(audio.volume(4), Some(vec![FULL]));
    }

    #[test]
    fn a_start_with_volumes_to_restore_watches_for_their_apps() {
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let audio = FakeAudio::default();
        let (ducking, journal, _) = ducking(left);
        let (_send, end) = run_session(&audio, ducking, None);
        std::thread::sleep(Duration::from_millis(50));
        // The player starts after the app.
        audio.play(stream(7, "player", &[HALF]));
        eventually(|| audio.volume(7) == Some(vec![FULL]));
        end.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(journal.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stream_still_opening_at_volume_0_keeps_the_entry() {
        let left = vec![Entry {
            key: "music".into(),
            saved: vec![FULL, FULL],
            ducked: vec![HALF, HALF],
        }];
        let (mut ducking, journal, _) = ducking(left.clone());
        assert_eq!(ducking.recover(&[stream(4, "music", &[0, 0])]), []);
        assert_eq!(*journal.lock().unwrap(), left);
        assert!(ducking.has_pending());
        // Once it has its volume, it gets the saved one back.
        assert_eq!(
            ducking.recover(&[stream(4, "music", &[HALF, HALF])]),
            [change(4, &[FULL, FULL])]
        );
    }

    #[test]
    fn a_stream_of_a_lowered_app_still_settling_keeps_the_entry() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        ducking.duck(0.5, &[stream(1, "player", &[FULL])]);
        // A second stream of the player opened a moment ago, at the volume
        // the server remembers, and one of the radio still shows 0.
        ducking.add(&stream(5, "radio", &[FULL]));
        ducking.confirm(&[]);
        let now = [
            stream(1, "player", &[HALF]),
            stream(2, "player", &[HALF]),
            stream(5, "radio", &[HALF]),
            stream(6, "radio", &[0]),
            stream(7, "other", &[HALF]),
        ];
        assert_eq!(
            ducking.restore(&now),
            [change(1, &[FULL]), change(5, &[FULL])]
        );
        ducking.confirm(&[]);
        let keys: Vec<String> = journal
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.key.clone())
            .collect();
        assert_eq!(keys, ["player", "radio"]);
        // Once they have settled, they get their volume back.
        assert_eq!(
            ducking.recover(&[stream(2, "player", &[HALF]), stream(6, "radio", &[HALF])]),
            [change(2, &[FULL]), change(6, &[FULL])]
        );
    }

    #[test]
    fn a_refused_lowering_does_not_count_as_lowered() {
        let (mut ducking, journal, _) = ducking(Vec::new());
        assert_eq!(
            ducking.duck(0.5, &[stream(1, "music", &[FULL])]),
            [change(1, &[HALF])]
        );
        ducking.confirm(&[1]);
        assert!(journal.lock().unwrap().is_empty());
        // Tried again, it is lowered from its unchanged volume.
        assert_eq!(
            ducking.add(&stream(1, "music", &[FULL])),
            [change(1, &[HALF])]
        );
    }

    #[test]
    fn an_entry_stays_while_another_stream_of_its_app_settles() {
        let left = vec![Entry {
            key: "player".into(),
            saved: vec![FULL],
            ducked: vec![HALF],
        }];
        let (mut ducking, _, _) = ducking(left);
        let settling = ["player".to_owned()];
        assert_eq!(
            ducking.recover_except(&[stream(2, "player", &[HALF])], &settling),
            [change(2, &[FULL])]
        );
        ducking.confirm(&[]);
        assert!(ducking.has_pending());
        assert_eq!(
            ducking.recover(&[stream(3, "player", &[HALF])]),
            [change(3, &[FULL])]
        );
        ducking.confirm(&[]);
        assert!(!ducking.has_pending());
    }

    #[test]
    fn lowers_nothing_without_a_journal() {
        let (mut ducking, _, fails) = ducking(Vec::new());
        *fails.lock().unwrap() = true;
        assert_eq!(ducking.duck(0.5, &[stream(1, "music", &[FULL])]), []);
        assert_eq!(ducking.restore(&[stream(1, "music", &[FULL])]), []);
    }

    #[test]
    fn leaves_silent_streams_alone_and_mutes_at_zero() {
        let (mut ducking, _, _) = ducking(Vec::new());
        let lowered = ducking.duck(0.0, &[stream(1, "quiet", &[0]), stream(2, "loud", &[FULL])]);
        assert_eq!(lowered, [change(2, &[0])]);
    }

    #[test]
    fn compares_volumes_across_channel_counts() {
        assert!(same(&[HALF, HALF], &[HALF + 10]));
        assert!(!same(&[HALF], &[FULL]));
        assert_eq!(fit(&[FULL, HALF], 1), [FULL]);
        assert_eq!(fit(&[HALF], 2), [HALF, HALF]);
    }

    #[test]
    fn names_streams_as_the_audio_server_remembers_them() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            restore_key(
                some("sink-input-by-media-role:music"),
                some("x"),
                None,
                None,
                None
            ),
            some("sink-input-by-media-role:music")
        );
        assert_eq!(
            restore_key(None, None, some("org.example.Player"), some("Player"), None),
            some("sink-input-by-application-id:org.example.Player")
        );
        assert_eq!(
            restore_key(None, None, None, some("Firefox"), some("Video")),
            some("sink-input-by-application-name:Firefox")
        );
        assert_eq!(restore_key(None, None, None, None, None), None);
    }

    #[test]
    fn a_flatpak_without_all_devices_may_change_only_its_own_streams() {
        // What PipeWire 1.6 reports for `flatpak run` without and with
        // `--device=all`.
        assert_eq!(access_of(Some("flatpak"), None), Access::OwnStreamsOnly);
        assert_eq!(access_of(Some("flatpak"), Some("Manager")), Access::Allowed);
        // The native app on PipeWire, and any app on PulseAudio.
        assert_eq!(access_of(Some("unrestricted"), None), Access::Allowed);
        assert_eq!(access_of(None, None), Access::Allowed);
    }

    #[test]
    fn keeps_the_journal_in_a_file() {
        let dir = std::env::temp_dir().join(format!("tw-ducking-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(JOURNAL);
        let entries = vec![Entry {
            key: "sink-input-by-application-name:Firefox".into(),
            saved: vec![FULL, FULL],
            ducked: vec![13107, 13107],
        }];
        assert!(save_journal(&path, &entries));
        assert_eq!(load_journal(&path), entries);
        assert!(save_journal(&path, &[]));
        assert!(!path.exists());
        assert_eq!(load_journal(&path), []);

        std::fs::write(&path, "[{\"key\": 3}]").unwrap();
        assert_eq!(load_journal(&path), []);
        assert!(path.with_extension("json.corrupt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
