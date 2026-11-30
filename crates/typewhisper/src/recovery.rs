//! Dictation recovery, as in the macOS app: every recording is written to a
//! WAV file while it runs, so that a dictation that fails, or a crash of the
//! app, does not lose what was said. A failed dictation's file stays as a
//! recovery recording, a successful one's joins the last three successes,
//! which are kept for a day to retry an incomplete result.
//!
//! The files are 16 kHz mono PCM16 WAV, as on macOS. A recording that failed
//! keeps its reason in the file's INFO comment, so that one file holds all
//! of it. Unlike on macOS, the file that was being recorded when the app
//! ended unexpectedly is recovered at the next start: its header gets its
//! length from the size of the file.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tw_platform::audio::SAMPLE_RATE;
use tw_platform::i18n::tr;

/// The folder in the app's data folder, the macOS app's name.
pub const DIRECTORY: &str = "dictation-recovery";
const ACTIVE: &str = "active-dictation-recovery.wav";
const FAILED_PREFIX: &str = "dictation-recovery-";
const RECENT_PREFIX: &str = "recent-dictation-";
const EXTENSION: &str = ".wav";
const MAX_RECENT: usize = 3;
const RECENT_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const HEADER_BYTES: u64 = 44;
const BYTES_PER_SAMPLE: u64 = 2;

/// How long recovery recordings stay, with the macOS app's stored values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    /// No recording is written at all, and the recent successes are not
    /// kept either.
    Immediately,
    Days(u32),
    Never,
}

impl Retention {
    /// In the order the settings list them.
    pub const ALL: [Retention; 8] = [
        Retention::Immediately,
        Retention::Days(1),
        Retention::Days(7),
        Retention::Days(30),
        Retention::Days(60),
        Retention::Days(90),
        Retention::Days(180),
        Retention::Never,
    ];
    pub const DEFAULT: Retention = Retention::Days(30);

    /// A stored value the settings do not offer gives the default.
    pub fn from_value(value: Option<i64>) -> Self {
        Self::ALL
            .into_iter()
            .find(|r| Some(r.value()) == value)
            .unwrap_or(Self::DEFAULT)
    }

    pub fn value(self) -> i64 {
        match self {
            Retention::Immediately => -1,
            Retention::Days(days) => i64::from(days),
            Retention::Never => 0,
        }
    }

    pub fn title(self) -> String {
        match self {
            Retention::Immediately => tr("Immediately (disable recovery)"),
            Retention::Days(1) => tr("1 day"),
            Retention::Days(7) => tr("7 days"),
            Retention::Days(30) => tr("30 days"),
            Retention::Days(60) => tr("60 days"),
            Retention::Days(90) => tr("90 days"),
            Retention::Days(180) => tr("180 days"),
            Retention::Days(days) => days.to_string(),
            Retention::Never => tr("Never"),
        }
    }

    pub fn keeps_files(self) -> bool {
        self != Retention::Immediately
    }
}

/// What a kept recording is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The dictation failed, or the app ended during it.
    Failed,
    /// One of the last successful dictations.
    Recent,
}

/// How a dictation ended, for what becomes of its recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End<'a> {
    /// Esc or the menu cancelled it.
    Cancelled,
    /// Too short to be a dictation.
    TooShort,
    /// The engine heard no speech in a recording that the macOS app drops
    /// as silence without transcribing it.
    Silent,
    /// The engine heard no speech; the reason is what the indicator said.
    Empty(&'a str),
    /// The recording, the engine or its plugin failed, for this reason.
    Failed(&'a str),
    Transcribed,
}

/// Whether a recording is kept, and as what, as the macOS app decides: a
/// cancelled, too short or silent recording goes, an empty result and every
/// failure can be transcribed again, and a success joins the recent ones.
pub fn keep_as(end: End<'_>) -> Option<(Kind, Option<&str>)> {
    match end {
        End::Cancelled | End::TooShort | End::Silent => None,
        End::Empty(reason) | End::Failed(reason) => Some((Kind::Failed, Some(reason))),
        End::Transcribed => Some((Kind::Recent, None)),
    }
}

/// A kept recording, as the Recovery page lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub path: PathBuf,
    pub kind: Kind,
    /// When it ended, the file's modification time.
    pub time: SystemTime,
    pub seconds: f64,
    /// Why the dictation failed.
    pub reason: Option<String>,
}

/// Writes the samples of the recording that runs to the active file. It
/// buffers about a quarter of a second, which is what an unexpected end of
/// the app can lose; dropping it writes the rest.
pub struct ActiveWriter {
    file: BufWriter<File>,
}

impl ActiveWriter {
    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        for sample in samples {
            // As on macOS: clamped, scaled and truncated.
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            self.file.write_all(&value.to_le_bytes())?;
        }
        Ok(())
    }
}

/// The recovery folder. Only the main thread uses it; the recording that
/// runs writes through its [`ActiveWriter`].
pub struct Store {
    dir: PathBuf,
    /// Numbers the files of this run of the app, as on macOS.
    serial: u64,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, serial: 0 }
    }

    fn active(&self) -> PathBuf {
        self.dir.join(ACTIVE)
    }

    /// Starts the active file for a new recording, unless `retention`
    /// writes none. A file left from an earlier recording is replaced; it is
    /// unlinked first, so that a recorder still finishing that recording
    /// writes into the old file and not into the new one.
    pub fn begin(&mut self, retention: Retention, now: SystemTime) -> Option<ActiveWriter> {
        self.apply_retention(retention, now);
        remove(&self.active());
        if !retention.keeps_files() {
            return None;
        }
        let started = (|| {
            fs::create_dir_all(&self.dir)?;
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .open(self.active())?;
            file.write_all(&header(0))?;
            Ok::<_, io::Error>(ActiveWriter {
                file: BufWriter::new(file),
            })
        })();
        started
            .inspect_err(|e| eprintln!("typewhisper: starting the recovery recording: {e}"))
            .ok()
    }

    /// Removes the active file, for a dictation that leaves nothing to keep.
    pub fn discard_active(&self) {
        remove(&self.active());
    }

    /// Keeps the finished active file as `kind`, or removes it when `keep`
    /// is `None`. The recorder must have stopped writing to it. Returns the
    /// new recording when one was kept.
    pub fn finish_active(
        &mut self,
        keep: Option<(Kind, Option<&str>)>,
        retention: Retention,
        now: SystemTime,
    ) -> Option<PathBuf> {
        let Some((kind, reason)) = keep.filter(|_| retention.keeps_files()) else {
            self.discard_active();
            self.apply_retention(retention, now);
            return None;
        };
        let kept = self.keep_active(kind, reason, now);
        self.apply_retention(retention, now);
        kept.filter(|path| path.exists())
    }

    /// Turns an active file that an unexpected end of the app left behind
    /// into a recovery recording, dated when it was last written to.
    pub fn recover_crashed(
        &mut self,
        reason: &str,
        retention: Retention,
        now: SystemTime,
    ) -> Option<PathBuf> {
        let modified = regular_file(&self.active())?.modified().ok()?;
        self.finish_active(Some((Kind::Failed, Some(reason))), retention, now)
            .inspect(|path| {
                let _ = File::options()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_modified(modified));
            })
    }

    fn keep_active(
        &mut self,
        kind: Kind,
        reason: Option<&str>,
        now: SystemTime,
    ) -> Option<PathBuf> {
        let active = self.active();
        let modified = regular_file(&active)?.modified().unwrap_or(now);
        match seal(&active, reason) {
            Ok(true) => {}
            Ok(false) => {
                remove(&active);
                return None;
            }
            Err(error) => {
                eprintln!("typewhisper: keeping the recovery recording: {error}");
                remove(&active);
                return None;
            }
        }
        let path = self.unique_path(kind, modified.min(now));
        match fs::rename(&active, &path) {
            Ok(()) => Some(path),
            Err(error) => {
                eprintln!("typewhisper: keeping the recovery recording: {error}");
                remove(&active);
                None
            }
        }
    }

    fn unique_path(&mut self, kind: Kind, time: SystemTime) -> PathBuf {
        self.serial += 1;
        let prefix = match kind {
            Kind::Failed => FAILED_PREFIX,
            Kind::Recent => RECENT_PREFIX,
        };
        let base = format!("{prefix}{}-{:04}", timestamp(time), self.serial);
        let mut path = self.dir.join(format!("{base}{EXTENSION}"));
        let mut collision = 2;
        while path.symlink_metadata().is_ok() {
            path = self.dir.join(format!("{base}-{collision}{EXTENSION}"));
            collision += 1;
        }
        path
    }

    /// The kept recordings, newest first.
    pub fn recordings(&self) -> Vec<Recording> {
        let mut recordings: Vec<Recording> = self
            .stored()
            .into_iter()
            .map(|(path, kind, time)| {
                let info = info(&path).unwrap_or_default();
                Recording {
                    path,
                    kind,
                    time,
                    seconds: info.data_bytes as f64
                        / (f64::from(SAMPLE_RATE) * BYTES_PER_SAMPLE as f64),
                    reason: info.reason,
                }
            })
            .collect();
        recordings.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.path.cmp(&a.path)));
        recordings
    }

    /// Recovery files by path, with their kind and modification time.
    fn stored(&self) -> Vec<(PathBuf, Kind, SystemTime)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let kind = stored_kind(entry.file_name().to_str()?)?;
                let path = entry.path();
                let time = regular_file(&path)?.modified().ok()?;
                Some((path, kind, time))
            })
            .collect()
    }

    /// Removes what `retention` no longer keeps: everything for Immediately,
    /// successes beyond the last three or older than a day, and recordings
    /// older than the chosen days. Returns whether anything went.
    pub fn apply_retention(&self, retention: Retention, now: SystemTime) -> bool {
        let mut stored = self.stored();
        if !retention.keeps_files() {
            remove(&self.active());
            stored.iter().for_each(|(path, ..)| remove(path));
            return !stored.is_empty();
        }
        stored.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
        let older_than = |time: SystemTime, age: Duration| {
            now.duration_since(time).is_ok_and(|elapsed| elapsed > age)
        };
        let mut removed = false;
        let mut recent = 0;
        for (path, kind, time) in &stored {
            let expired = match retention {
                Retention::Days(days) => older_than(*time, DAY * days),
                _ => false,
            };
            let surplus = *kind == Kind::Recent && {
                recent += 1;
                recent > MAX_RECENT || older_than(*time, RECENT_LIFETIME)
            };
            if expired || surplus {
                remove(path);
                removed = true;
            }
        }
        removed
    }

    /// Removes one kept recording; other paths are left alone.
    pub fn discard(&self, path: &Path) {
        let ours = path.parent() == Some(self.dir.as_path())
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| stored_kind(n).is_some());
        if ours {
            remove(path);
        }
    }

    pub fn discard_all(&self) {
        for (path, ..) in self.stored() {
            remove(&path);
        }
    }
}

/// A regular file at `path`, never what a link points to.
fn regular_file(path: &Path) -> Option<fs::Metadata> {
    path.symlink_metadata()
        .ok()
        .filter(|m| m.file_type().is_file())
}

/// Removes a file the store made; a link or a folder in its place stays.
fn remove(path: &Path) {
    if regular_file(path).is_some() {
        let _ = fs::remove_file(path);
    }
}

/// The kind of a file the store named: the prefix, the time as
/// `yyyyMMdd-HHmmss-SSS`, a serial number and maybe a collision number.
fn stored_kind(name: &str) -> Option<Kind> {
    let (kind, rest) = if let Some(rest) = name.strip_prefix(RECENT_PREFIX) {
        (Kind::Recent, rest)
    } else {
        (Kind::Failed, name.strip_prefix(FAILED_PREFIX)?)
    };
    let parts: Vec<&str> = rest.strip_suffix(EXTENSION)?.split('-').collect();
    let digits = |part: &str, length: Option<usize>| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && length.is_none_or(|l| part.len() == l)
    };
    let valid = matches!(parts.len(), 4 | 5)
        && digits(parts[0], Some(8))
        && digits(parts[1], Some(6))
        && digits(parts[2], Some(3))
        && parts[3].len() >= 4
        && digits(parts[3], None)
        && parts.get(4).is_none_or(|p| digits(p, None));
    valid.then_some(kind)
}

/// `yyyyMMdd-HHmmss-SSS` in UTC, the macOS app's pattern for file names.
fn timestamp(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    let (year, month, day) = civil_date((seconds / 86_400) as i64);
    let rest = seconds % 86_400;
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}-{:03}",
        rest / 3600,
        rest / 60 % 60,
        rest % 60,
        since.subsec_millis()
    )
}

/// The calendar date of a day since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_date(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A 44-byte header for 16 kHz mono PCM16 with `data_bytes` of samples.
fn header(data_bytes: u32) -> [u8; 44] {
    let mut header = [0u8; 44];
    let byte_rate = SAMPLE_RATE * BYTES_PER_SAMPLE as u32;
    let parts: [&[u8]; 13] = [
        b"RIFF",
        &36u32.saturating_add(data_bytes).to_le_bytes(),
        b"WAVE",
        b"fmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &1u16.to_le_bytes(),
        &SAMPLE_RATE.to_le_bytes(),
        &byte_rate.to_le_bytes(),
        &(BYTES_PER_SAMPLE as u16).to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &data_bytes.to_le_bytes(),
    ];
    let mut at = 0;
    for part in parts {
        header[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    }
    header
}

/// Finishes a WAV file that was written with an empty header: the header
/// gets the length of the samples, an odd last byte goes, and `reason`
/// follows as the INFO comment. False when it holds no samples.
fn seal(path: &Path, reason: Option<&str>) -> io::Result<bool> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    let data = (length.saturating_sub(HEADER_BYTES) & !1).min(u64::from(u32::MAX) - 1024);
    if data == 0 {
        return Ok(false);
    }
    file.set_len(HEADER_BYTES + data)?;
    let mut list = Vec::new();
    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
        let mut text = reason.as_bytes().to_vec();
        text.push(0);
        let comment_size = text.len() as u32;
        if text.len() % 2 == 1 {
            text.push(0);
        }
        list.extend_from_slice(b"LIST");
        list.extend_from_slice(&(4 + 8 + text.len() as u32).to_le_bytes());
        list.extend_from_slice(b"INFO");
        list.extend_from_slice(b"ICMT");
        list.extend_from_slice(&comment_size.to_le_bytes());
        list.extend_from_slice(&text);
    }
    let mut head = header(data as u32);
    let riff = (36 + data + list.len() as u64) as u32;
    head[4..8].copy_from_slice(&riff.to_le_bytes());
    file.seek(SeekFrom::End(0))?;
    file.write_all(&list)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&head)?;
    Ok(true)
}

#[derive(Debug, Default, PartialEq)]
struct Info {
    data_offset: u64,
    data_bytes: u64,
    reason: Option<String>,
}

/// Reads where a recovery file's samples are and its comment. A file whose
/// header says no samples, or more than it holds, was not sealed: its
/// samples run to the end.
fn info(path: &Path) -> io::Result<Info> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff)?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a WAV file"));
    }
    let mut info = Info::default();
    let mut format_ok = false;
    let mut at = 12;
    while at + 8 <= length {
        file.seek(SeekFrom::Start(at))?;
        let mut chunk = [0u8; 8];
        file.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        let body = at + 8;
        match &chunk[0..4] {
            b"fmt " => {
                let mut format = [0u8; 16];
                file.read_exact(&mut format)?;
                let pcm = u16::from_le_bytes([format[0], format[1]]) == 1;
                let mono = u16::from_le_bytes([format[2], format[3]]) == 1;
                let rate = u32::from_le_bytes(format[4..8].try_into().unwrap()) == SAMPLE_RATE;
                let bits = u16::from_le_bytes([format[14], format[15]]) == 16;
                format_ok = pcm && mono && rate && bits;
            }
            b"data" => {
                let rest = (length - body) & !1;
                let bytes = if size == 0 || size > rest { rest } else { size };
                info.data_offset = body;
                info.data_bytes = bytes;
                if bytes != size {
                    // Not sealed, so nothing follows the samples.
                    break;
                }
            }
            b"LIST" if (4..=64 * 1024).contains(&size) => {
                let mut list = vec![0u8; size as usize];
                file.read_exact(&mut list)?;
                info.reason = comment(&list).or(info.reason);
            }
            _ => {}
        }
        at = body + size + size % 2;
    }
    if !format_ok || info.data_offset == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a 16 kHz mono PCM16 recording",
        ));
    }
    Ok(info)
}

/// The ICMT text of a LIST chunk's body.
fn comment(list: &[u8]) -> Option<String> {
    let mut rest = list.strip_prefix(b"INFO")?;
    while rest.len() >= 8 {
        let size = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        let body = rest.get(8..8 + size)?;
        if &rest[0..4] == b"ICMT" {
            let text = String::from_utf8_lossy(body);
            return Some(text.trim_end_matches('\0').to_owned()).filter(|t| !t.is_empty());
        }
        rest = rest.get(8 + size + size % 2..)?;
    }
    None
}

/// The samples of a recovery recording, from -1 to 1.
pub fn read_samples(path: &Path) -> io::Result<Vec<f32>> {
    let info = info(path)?;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(info.data_offset))?;
    let mut bytes = Vec::with_capacity(info.data_bytes as usize);
    file.take(info.data_bytes).read_to_end(&mut bytes)?;
    let (pairs, _) = bytes.as_chunks::<2>();
    Ok(pairs
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / f32::from(i16::MAX))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tw-recovery-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Times before the files' own modification times, which are the real
    /// clock's until a test sets them.
    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
    }

    /// Records `samples` into the active file the way a dictation does.
    fn record(store: &mut Store, samples: &[f32], now: SystemTime) {
        let mut writer = store.begin(Retention::DEFAULT, now).unwrap();
        writer.write(samples).unwrap();
    }

    fn set_time(path: &Path, time: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn the_retention_keeps_the_macos_values() {
        let values: Vec<i64> = Retention::ALL.iter().map(|r| r.value()).collect();
        assert_eq!(values, [-1, 1, 7, 30, 60, 90, 180, 0]);
        assert_eq!(Retention::from_value(None), Retention::Days(30));
        assert_eq!(Retention::from_value(Some(-1)), Retention::Immediately);
        assert_eq!(Retention::from_value(Some(0)), Retention::Never);
        assert_eq!(Retention::from_value(Some(14)), Retention::Days(30));
        assert!(!Retention::Immediately.keeps_files());
        assert!(Retention::Never.keeps_files());
    }

    #[test]
    fn failures_are_kept_and_cancels_are_not() {
        assert_eq!(keep_as(End::Cancelled), None);
        assert_eq!(keep_as(End::TooShort), None);
        assert_eq!(keep_as(End::Silent), None);
        assert_eq!(
            keep_as(End::Empty("No speech")),
            Some((Kind::Failed, Some("No speech")))
        );
        assert_eq!(
            keep_as(End::Failed("Server down")),
            Some((Kind::Failed, Some("Server down")))
        );
        assert_eq!(keep_as(End::Transcribed), Some((Kind::Recent, None)));
    }

    #[test]
    fn writes_and_reads_the_recording_with_its_reason() {
        let folder = Folder::new("roundtrip");
        let mut store = Store::new(folder.0.clone());
        let samples: Vec<f32> = (0..16_000)
            .map(|i| ((i % 200) as f32 / 100.0) - 1.0)
            .collect();
        record(&mut store, &samples, at(0));
        let kept = store
            .finish_active(
                keep_as(End::Failed("The server could not be reached.")),
                Retention::DEFAULT,
                at(1),
            )
            .unwrap();
        assert!(!folder.0.join(ACTIVE).exists());
        let name = kept.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(FAILED_PREFIX), "{name}");
        assert_eq!(stored_kind(name), Some(Kind::Failed));

        let read = read_samples(&kept).unwrap();
        assert_eq!(read.len(), samples.len());
        assert!(read.iter().zip(&samples).all(|(a, b)| (a - b).abs() < 1e-4));
        let recordings = store.recordings();
        assert_eq!(recordings.len(), 1);
        assert_eq!(recordings[0].kind, Kind::Failed);
        assert_eq!(recordings[0].seconds, 1.0);
        assert_eq!(
            recordings[0].reason.as_deref(),
            Some("The server could not be reached.")
        );

        // A standard header: RIFF size and data size match the file.
        let bytes = fs::read(&kept).unwrap();
        let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff + 8, bytes.len());
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
            32_000
        );
    }

    #[test]
    fn successes_join_the_recent_ones_without_a_reason() {
        let folder = Folder::new("success");
        let mut store = Store::new(folder.0.clone());
        record(&mut store, &[0.5; 800], at(0));
        let kept = store
            .finish_active(keep_as(End::Transcribed), Retention::DEFAULT, at(1))
            .unwrap();
        assert!(
            kept.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(RECENT_PREFIX)
        );
        let recordings = store.recordings();
        assert_eq!(recordings[0].kind, Kind::Recent);
        assert_eq!(recordings[0].reason, None);
        assert_eq!(recordings[0].seconds, 0.05);
    }

    #[test]
    fn a_cancelled_or_empty_recording_leaves_no_file() {
        let folder = Folder::new("cancel");
        let mut store = Store::new(folder.0.clone());
        record(&mut store, &[0.5; 800], at(0));
        assert_eq!(
            store.finish_active(keep_as(End::Cancelled), Retention::DEFAULT, at(1)),
            None
        );
        record(&mut store, &[], at(2));
        assert_eq!(
            store.finish_active(keep_as(End::Failed("x")), Retention::DEFAULT, at(3)),
            None
        );
        assert!(folder.names().is_empty(), "{:?}", folder.names());
    }

    #[test]
    fn immediately_writes_nothing_and_removes_what_was_kept() {
        let folder = Folder::new("immediately");
        let mut store = Store::new(folder.0.clone());
        record(&mut store, &[0.5; 800], at(0));
        store.finish_active(keep_as(End::Failed("x")), Retention::DEFAULT, at(1));
        assert_eq!(store.recordings().len(), 1);

        assert!(store.begin(Retention::Immediately, at(2)).is_none());
        assert!(folder.names().is_empty(), "{:?}", folder.names());
        assert_eq!(
            store.finish_active(keep_as(End::Transcribed), Retention::Immediately, at(3)),
            None
        );
        assert!(folder.names().is_empty());
    }

    #[test]
    fn keeps_the_last_three_successes_for_a_day() {
        let folder = Folder::new("recent");
        let mut store = Store::new(folder.0.clone());
        for i in 0..5 {
            record(&mut store, &[0.5; 800], at(i * 10));
            let kept = store
                .finish_active(keep_as(End::Transcribed), Retention::Never, at(i * 10))
                .unwrap();
            set_time(&kept, at(i * 10));
        }
        record(&mut store, &[0.5; 800], at(100));
        let failed = store
            .finish_active(keep_as(End::Failed("x")), Retention::Never, at(100))
            .unwrap();
        set_time(&failed, at(100));
        store.apply_retention(Retention::Never, at(200));
        let kinds: Vec<Kind> = store.recordings().iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            [Kind::Failed, Kind::Recent, Kind::Recent, Kind::Recent]
        );

        // A day later the successes are gone, the failure stays.
        assert!(store.apply_retention(Retention::Never, at(40 + 24 * 3600 + 1)));
        let left: Vec<PathBuf> = store.recordings().into_iter().map(|r| r.path).collect();
        assert_eq!(left, [failed]);
    }

    #[test]
    fn removes_recordings_older_than_the_chosen_days() {
        let folder = Folder::new("days");
        let mut store = Store::new(folder.0.clone());
        record(&mut store, &[0.5; 800], at(0));
        let old = store
            .finish_active(keep_as(End::Failed("x")), Retention::Days(7), at(0))
            .unwrap();
        set_time(&old, at(0));
        let week = 7 * 24 * 3600;
        assert!(!store.apply_retention(Retention::Days(7), at(week)));
        assert!(!store.apply_retention(Retention::Never, at(week * 52)));
        assert!(store.apply_retention(Retention::Days(7), at(week + 1)));
        assert!(store.recordings().is_empty());
    }

    #[test]
    fn recovers_the_recording_of_a_crash_at_the_next_start() {
        let folder = Folder::new("crash");
        let mut store = Store::new(folder.0.clone());
        // The app ended while recording: the header still says no samples.
        record(&mut store, &[0.25; 4000], at(0));
        let active = folder.0.join(ACTIVE);
        set_time(&active, at(5));
        let info = info(&active).unwrap();
        assert_eq!(info.data_bytes, 8000);
        assert_eq!(read_samples(&active).unwrap().len(), 4000);

        let mut next = Store::new(folder.0.clone());
        let kept = next
            .recover_crashed("TypeWhisper quit.", Retention::DEFAULT, at(60))
            .unwrap();
        assert!(!active.exists());
        let recordings = next.recordings();
        assert_eq!(recordings.len(), 1);
        assert_eq!(recordings[0].path, kept);
        assert_eq!(recordings[0].time, at(5));
        assert_eq!(recordings[0].seconds, 0.25);
        assert_eq!(recordings[0].reason.as_deref(), Some("TypeWhisper quit."));
        // Named after the time of the crash, not of the start.
        let name = format!("{FAILED_PREFIX}{}-0001{EXTENSION}", timestamp(at(5)));
        assert_eq!(kept, folder.0.join(name));

        // Nothing left over: nothing recovered.
        assert_eq!(next.recover_crashed("x", Retention::DEFAULT, at(61)), None);
        // An empty file left over goes.
        File::create(&active)
            .unwrap()
            .write_all(&header(0))
            .unwrap();
        assert_eq!(next.recover_crashed("x", Retention::DEFAULT, at(62)), None);
        assert!(!active.exists());
    }

    #[test]
    fn a_new_recording_replaces_a_leftover_active_file() {
        let folder = Folder::new("replace");
        let mut store = Store::new(folder.0.clone());
        let mut first = store.begin(Retention::DEFAULT, at(0)).unwrap();
        first.write(&[0.5; 800]).unwrap();
        let mut second = store.begin(Retention::DEFAULT, at(1)).unwrap();
        // The first recorder finishes into its own, unlinked file.
        first.write(&[0.5; 8000]).unwrap();
        drop(first);
        second.write(&[0.5; 1600]).unwrap();
        drop(second);
        let kept = store
            .finish_active(keep_as(End::Transcribed), Retention::DEFAULT, at(2))
            .unwrap();
        assert_eq!(read_samples(&kept).unwrap().len(), 1600);
    }

    #[test]
    fn discards_only_its_own_files() {
        let folder = Folder::new("discard");
        let mut store = Store::new(folder.0.clone());
        for i in 0..2 {
            record(&mut store, &[0.5; 800], at(i));
            store.finish_active(keep_as(End::Failed("x")), Retention::DEFAULT, at(i));
        }
        fs::write(folder.0.join("notes.wav"), b"mine").unwrap();
        let outside =
            std::env::temp_dir().join(format!("tw-recovery-outside-{}", std::process::id()));
        fs::write(&outside, b"mine").unwrap();
        store.discard(&outside);
        assert!(outside.exists());
        let _ = fs::remove_file(&outside);

        let first = store.recordings()[0].path.clone();
        store.discard(&first);
        assert_eq!(store.recordings().len(), 1);
        store.discard_all();
        assert!(store.recordings().is_empty());
        assert_eq!(folder.names(), ["notes.wav"]);
    }

    #[test]
    fn knows_the_names_it_gives() {
        assert_eq!(
            stored_kind("dictation-recovery-20261130-142233-123-0001.wav"),
            Some(Kind::Failed)
        );
        assert_eq!(
            stored_kind("recent-dictation-20261130-142233-123-0012-2.wav"),
            Some(Kind::Recent)
        );
        assert_eq!(stored_kind(ACTIVE), None);
        assert_eq!(stored_kind("dictation-recovery-2026-1.wav"), None);
        assert_eq!(
            stored_kind("dictation-recovery-20261130-142233-123-001.wav"),
            None
        );
        assert_eq!(
            stored_kind("dictation-recovery-20261130-142233-123-0001.m4a"),
            None
        );
        assert_eq!(civil_date(0), (1970, 1, 1));
        let time = UNIX_EPOCH + Duration::from_millis(1_800_000_005_123);
        assert_eq!(timestamp(time), "20270115-080005-123");
        assert_eq!(civil_date(20_513), (2026, 3, 1));
    }

    #[test]
    fn rejects_other_audio() {
        let folder = Folder::new("other");
        fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("stereo.wav");
        let mut bytes = header(4).to_vec();
        bytes[22] = 2;
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        fs::write(&path, &bytes).unwrap();
        assert!(read_samples(&path).is_err());
        fs::write(&path, b"RIFF").unwrap();
        assert!(read_samples(&path).is_err());
    }
}
