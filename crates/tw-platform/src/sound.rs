//! Short sounds that TypeWhisper plays itself, such as the cue when a
//! recording starts, through the PulseAudio API as in `audio`.
//!
//! The app's own sounds are WAV files built into it. Other files, such as the
//! desktop's sound theme in Ogg Vorbis or a sound the user added, are read
//! with libsndfile. The PulseAudio client library links it, so it is wherever
//! the app can play sound, in Flatpak's runtime as well; the app loads it
//! when it first needs it and links nothing new.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use libpulse_binding::context::{Context, FlagSet as ContextFlags, State as ContextState};
use libpulse_binding::mainloop::standard::Mainloop;
use libpulse_binding::proplist::{Proplist, properties};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::{FlagSet as StreamFlags, SeekMode, State as StreamState, Stream};
use libpulse_binding::time::MicroSeconds;

/// Marks the streams of these sounds, so that ducking leaves them at their
/// volume. The audio server passes the property on to every client that
/// lists the streams.
pub const STREAM_MARKER: &str = "typewhisper.sound";
/// Longer files are cut, so that a song chosen by mistake does not fill the
/// memory.
const MAX_DURATION: Duration = Duration::from_secs(10);
/// How often a playing sound checks whether it was stopped.
const STOP_CHECK: Duration = Duration::from_millis(20);
/// How long a sound may take to reach the audio server and play before it
/// counts as failed.
const PLAY_TIMEOUT: Duration = Duration::from_secs(15);

/// A decoded sound: interleaved samples from -1 to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub rate: u32,
    pub channels: u8,
    pub samples: Vec<f32>,
}

impl Clip {
    pub fn duration(&self) -> Duration {
        let frames = self.samples.len() / usize::from(self.channels.max(1));
        Duration::from_secs_f64(frames as f64 / f64::from(self.rate.max(1)))
    }

    /// Reads a WAV file with 16-bit or 32-bit float samples, the formats of
    /// the sounds built into the app.
    pub fn from_wav(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err("not a WAV file".into());
        }
        let mut format = None;
        let mut rest = &bytes[12..];
        while rest.len() >= 8 {
            let id = &rest[..4];
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            let body = rest.get(8..8 + size).ok_or("the WAV file is cut off")?;
            match id {
                b"fmt " if body.len() >= 16 => {
                    let field = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
                    let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                    format = Some((field(0), field(2), rate, field(14)));
                }
                b"data" => {
                    let (encoding, channels, rate, bits) =
                        format.ok_or("the WAV file has no format")?;
                    let channels = u8::try_from(channels)
                        .ok()
                        .filter(|c| (1..=8).contains(c))
                        .ok_or("unsupported number of channels")?;
                    let samples = match (encoding, bits) {
                        (1, 16) => body
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                            .collect(),
                        (3, 32) => body
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_le_bytes(*b))
                            .collect(),
                        _ => return Err("unsupported WAV sample format".into()),
                    };
                    return Ok(Self {
                        rate,
                        channels,
                        samples,
                    }
                    .cut());
                }
                _ => {}
            }
            // Chunks are padded to an even size.
            rest = rest.get(8 + size + size % 2..).unwrap_or_default();
        }
        Err("the WAV file has no samples".into())
    }

    /// Reads any file libsndfile can: WAV, AIFF, FLAC, Ogg Vorbis, Opus and
    /// MP3, among others.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let library = sndfile()?;
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|e| format!("{e}"))?;
        let mut info = SfInfo::default();
        // SAFETY: the name is a valid C string and `info` a zeroed SF_INFO,
        // as sf_open expects for reading.
        let file = unsafe { (library.open)(name.as_ptr(), SFM_READ, &mut info) };
        if file.is_null() {
            // SAFETY: sf_strerror(NULL) describes the last failed open.
            let reason = unsafe { CStr::from_ptr((library.strerror)(std::ptr::null_mut())) };
            return Err(reason.to_string_lossy().into_owned());
        }
        let decoded = (|| {
            let channels = u8::try_from(info.channels)
                .ok()
                .filter(|c| (1..=8).contains(c))
                .ok_or("unsupported number of channels")?;
            let rate = u32::try_from(info.samplerate)
                .ok()
                .filter(|r| *r > 0)
                .ok_or("unsupported sample rate")?;
            let most = MAX_DURATION.as_secs() as i64 * i64::from(rate);
            let frames = info.frames.clamp(0, most);
            let mut samples = vec![0f32; frames as usize * usize::from(channels)];
            // SAFETY: the buffer holds `frames` frames of `channels` samples.
            let read = unsafe { (library.readf_float)(file, samples.as_mut_ptr(), frames) };
            samples.truncate(read.max(0) as usize * usize::from(channels));
            Ok(Self {
                rate,
                channels,
                samples,
            })
        })();
        // SAFETY: `file` came from sf_open and is closed once.
        unsafe { (library.close)(file) };
        decoded
    }

    fn cut(mut self) -> Self {
        let most =
            MAX_DURATION.as_secs() as usize * self.rate as usize * usize::from(self.channels);
        self.samples.truncate(most);
        self
    }
}

/// A sound that plays. Dropping it lets the sound play to its end.
pub struct Playback {
    stopped: Arc<AtomicBool>,
}

impl Playback {
    /// Ends the sound where it is, as a new preview does with the last one.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
}

/// Plays `clip` on the default output, on a thread of its own. `name` is
/// what the desktop's sound settings call the stream.
pub fn play(clip: Arc<Clip>, name: &str) -> Playback {
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    let name = name.to_owned();
    let spawned = std::thread::Builder::new()
        .name("tw-sound".into())
        .spawn(move || {
            if let Err(error) = play_now(&clip, &name, &flag) {
                eprintln!("typewhisper: playing the sound \"{name}\": {error}");
            }
        });
    if let Err(error) = spawned {
        eprintln!("typewhisper: the sound cannot be played: {error}");
    }
    Playback { stopped }
}

/// Plays the clip to its end or until `stopped`.
fn play_now(clip: &Clip, name: &str, stopped: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + PLAY_TIMEOUT;
    let mut mainloop = Mainloop::new().ok_or("no main loop")?;
    let mut client = Proplist::new().ok_or("no property list")?;
    let _ = client.set_str(properties::APPLICATION_NAME, "TypeWhisper");
    let _ = client.set_str(
        properties::APPLICATION_ICON_NAME,
        "com.typewhisper.TypeWhisper",
    );
    let mut context =
        Context::new_with_proplist(&mainloop, "TypeWhisper", &client).ok_or("no context")?;
    context
        .connect(None, ContextFlags::NOAUTOSPAWN, None)
        .map_err(|e| format!("{e}"))?;
    while context.get_state() != ContextState::Ready {
        if matches!(
            context.get_state(),
            ContextState::Failed | ContextState::Terminated
        ) {
            return Err("no connection to the audio server".into());
        }
        step(&mut mainloop, deadline)?;
    }

    let spec = Spec {
        format: Format::F32le,
        channels: clip.channels,
        rate: clip.rate,
    };
    if !spec.is_valid() {
        return Err("unsupported sound format".into());
    }
    let mut properties = Proplist::new().ok_or("no property list")?;
    let _ = properties.set_str(properties::MEDIA_NAME, name);
    let _ = properties.set_str(STREAM_MARKER, "1");
    let mut stream = Stream::new_with_proplist(&mut context, name, &spec, None, &mut properties)
        .ok_or("no stream")?;
    stream
        .connect_playback(None, None, StreamFlags::NOFLAGS, None, None)
        .map_err(|e| format!("{e}"))?;
    while stream.get_state() != StreamState::Ready {
        if matches!(
            stream.get_state(),
            StreamState::Failed | StreamState::Terminated
        ) {
            return Err("the audio server refused the stream".into());
        }
        step(&mut mainloop, deadline)?;
    }

    let bytes: Vec<u8> = clip.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let frame = spec.frame_size();
    let mut written = 0;
    while written < bytes.len() {
        if stopped.load(Ordering::Acquire) {
            disconnect(&mut stream, &mut context);
            return Ok(());
        }
        let room = stream.writable_size().unwrap_or(0);
        let size = room.min(bytes.len() - written) / frame * frame;
        if size > 0 {
            stream
                .write_copy(&bytes[written..written + size], 0, SeekMode::Relative)
                .map_err(|e| format!("{e}"))?;
            written += size;
        } else {
            step(&mut mainloop, deadline)?;
        }
    }
    // The stream lives until the server has played what it holds.
    let drained = Rc::new(Cell::new(false));
    let done = Rc::clone(&drained);
    let _operation = stream.drain(Some(Box::new(move |_| done.set(true))));
    while !drained.get() {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        if stream.get_state() != StreamState::Ready {
            return Err("the stream ended unexpectedly".into());
        }
        step(&mut mainloop, deadline)?;
    }
    disconnect(&mut stream, &mut context);
    Ok(())
}

fn disconnect(stream: &mut Stream, context: &mut Context) {
    let _ = stream.disconnect();
    context.disconnect();
}

/// Runs the main loop for what is due, waiting at most `STOP_CHECK`.
fn step(mainloop: &mut Mainloop, deadline: Instant) -> Result<(), String> {
    if Instant::now() > deadline {
        return Err("the audio server did not answer in time".into());
    }
    let timeout = MicroSeconds(STOP_CHECK.as_micros() as u64);
    mainloop
        .prepare(Some(timeout))
        .map_err(|e| format!("{e}"))?;
    mainloop.poll().map_err(|e| format!("{e}"))?;
    mainloop.dispatch().map_err(|e| format!("{e}"))?;
    Ok(())
}

/// The folders of the desktop's sound themes, after the XDG base directory
/// spec: the user's own first, then the system's.
pub fn theme_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(
            system
                .split(':')
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
        )
        .map(|dir| dir.join("sounds"))
        .collect()
}

/// The file of the sound `name`, such as `complete`, in the sound theme
/// `theme` or the themes it inherits from, as the XDG sound theme spec
/// looks for it. Every theme falls back to `freedesktop`. A `.disabled`
/// file switches the sound off.
pub fn theme_sound(folders: &[PathBuf], theme: &str, name: &str) -> Option<PathBuf> {
    let mut themes = vec![theme.to_owned()];
    let mut index = 0;
    while let Some(current) = themes.get(index).cloned() {
        let index_file = index_theme(folders, &current);
        let directories = index_file
            .as_deref()
            .and_then(|text| key(text, "Directories"))
            .unwrap_or_else(|| vec!["stereo".to_owned()]);
        for folder in folders {
            let dir = folder.join(&current);
            for subdirectory in &directories {
                let base = match subdirectory.as_str() {
                    "." => dir.clone(),
                    other => dir.join(other),
                };
                for extension in ["disabled", "oga", "ogg", "wav"] {
                    let file = base.join(format!("{name}.{extension}"));
                    if file.is_file() {
                        return (extension != "disabled").then_some(file);
                    }
                }
            }
        }
        let parents = index_file
            .as_deref()
            .and_then(|text| key(text, "Inherits"))
            .unwrap_or_default();
        for parent in parents {
            if !themes.contains(&parent) {
                themes.push(parent);
            }
        }
        index += 1;
        if index == themes.len() && !themes.iter().any(|t| t == "freedesktop") {
            themes.push("freedesktop".into());
        }
    }
    None
}

/// The first `index.theme` of `theme`.
fn index_theme(folders: &[PathBuf], theme: &str) -> Option<String> {
    folders
        .iter()
        .find_map(|f| std::fs::read_to_string(f.join(theme).join("index.theme")).ok())
}

/// The comma-separated list under `key` in an `index.theme`, such as the
/// theme's `Directories`, where `.` is the theme's own folder.
fn key(text: &str, key: &str) -> Option<Vec<String>> {
    let prefix = format!("{key}=");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        })
}

/// `SF_INFO` of sndfile.h.
#[repr(C)]
#[derive(Default)]
struct SfInfo {
    frames: i64,
    samplerate: c_int,
    channels: c_int,
    format: c_int,
    sections: c_int,
    seekable: c_int,
}

const SFM_READ: c_int = 0x10;
const RTLD_NOW: c_int = 2;

unsafe extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

type SfOpen = unsafe extern "C" fn(*const c_char, c_int, *mut SfInfo) -> *mut c_void;
type SfReadfFloat = unsafe extern "C" fn(*mut c_void, *mut f32, i64) -> i64;
type SfClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type SfStrerror = unsafe extern "C" fn(*mut c_void) -> *const c_char;

/// The functions of libsndfile the app calls.
struct Sndfile {
    open: SfOpen,
    readf_float: SfReadfFloat,
    close: SfClose,
    strerror: SfStrerror,
}

fn sndfile() -> Result<&'static Sndfile, String> {
    static LIBRARY: OnceLock<Result<Sndfile, String>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            // SAFETY: dlopen and dlsym get valid C strings; each symbol is
            // cast to the signature sndfile.h declares for it. The library
            // stays loaded for the life of the process.
            unsafe {
                let handle = dlopen(c"libsndfile.so.1".as_ptr(), RTLD_NOW);
                if handle.is_null() {
                    let reason = dlerror();
                    return Err(if reason.is_null() {
                        "libsndfile cannot be loaded".into()
                    } else {
                        CStr::from_ptr(reason).to_string_lossy().into_owned()
                    });
                }
                let symbol = |name: &CStr| {
                    let pointer = dlsym(handle, name.as_ptr());
                    (!pointer.is_null())
                        .then_some(pointer)
                        .ok_or_else(|| format!("libsndfile has no {}", name.to_string_lossy()))
                };
                Ok(Sndfile {
                    open: std::mem::transmute::<*mut c_void, SfOpen>(symbol(c"sf_open")?),
                    readf_float: std::mem::transmute::<*mut c_void, SfReadfFloat>(symbol(
                        c"sf_readf_float",
                    )?),
                    close: std::mem::transmute::<*mut c_void, SfClose>(symbol(c"sf_close")?),
                    strerror: std::mem::transmute::<*mut c_void, SfStrerror>(symbol(
                        c"sf_strerror",
                    )?),
                })
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(encoding: u16, bits: u16, channels: u16, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        bytes.extend(b"fmt \x10\0\0\0");
        bytes.extend(encoding.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(8000u32.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        // An odd chunk the reader skips, with its padding byte.
        bytes.extend(b"LIST\x03\0\0\0abc\0");
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes
    }

    #[test]
    fn reads_16_bit_and_float_wav_files() {
        let pcm = [0x00, 0x40, 0x00, 0xc0, 0xff, 0x7f, 0x00, 0x00];
        let clip = Clip::from_wav(&wav(1, 16, 2, &pcm)).unwrap();
        assert_eq!(clip.channels, 2);
        assert_eq!(clip.rate, 8000);
        assert_eq!(clip.samples[..2], [0.5, -0.5]);
        assert!((clip.samples[2] - 1.0).abs() < 1e-4);
        assert_eq!(clip.duration(), Duration::from_secs_f64(2.0 / 8000.0));

        let float: Vec<u8> = [0.25f32, -1.0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let clip = Clip::from_wav(&wav(3, 32, 1, &float)).unwrap();
        assert_eq!(clip.samples, [0.25, -1.0]);
    }

    #[test]
    fn rejects_what_it_cannot_play() {
        assert!(Clip::from_wav(b"not a wav").is_err());
        assert!(Clip::from_wav(&wav(1, 24, 1, &[0; 6])).is_err());
        assert!(Clip::from_wav(&wav(1, 16, 0, &[0; 4])).is_err());
        let mut cut = wav(1, 16, 1, &[0; 8]);
        cut.truncate(cut.len() - 2);
        assert!(Clip::from_wav(&cut).is_err());
    }

    #[test]
    fn finds_theme_sounds_through_inheritance() {
        let root = std::env::temp_dir().join(format!("tw-sound-theme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let user = root.join("user");
        let system = root.join("system");
        let write = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            system.join("ocean/index.theme"),
            "[Sound Theme]\nInherits=extra\n",
        );
        write(system.join("ocean/stereo/bell.oga"), "");
        write(system.join("extra/stereo/message.wav"), "");
        write(system.join("freedesktop/stereo/complete.oga"), "");
        write(system.join("freedesktop/stereo/bell.oga"), "");
        // The user's own theme folder comes first and can switch a sound off.
        write(user.join("ocean/stereo/dialog-warning.disabled"), "");
        write(system.join("freedesktop/stereo/dialog-warning.oga"), "");
        let folders = [user.clone(), system.clone()];

        let found = |name| theme_sound(&folders, "ocean", name);
        assert_eq!(found("bell"), Some(system.join("ocean/stereo/bell.oga")));
        assert_eq!(
            found("message"),
            Some(system.join("extra/stereo/message.wav"))
        );
        assert_eq!(
            found("complete"),
            Some(system.join("freedesktop/stereo/complete.oga"))
        );
        assert_eq!(found("dialog-warning"), None);
        assert_eq!(found("missing"), None);
        assert_eq!(
            theme_sound(&folders, "unknown", "complete"),
            Some(system.join("freedesktop/stereo/complete.oga"))
        );
        // GNOME's own alert sound lives in a theme whose files sit in its
        // folder, and can switch an inherited sound off there.
        write(
            user.join("__custom/index.theme"),
            "[Sound Theme]\nInherits=freedesktop\nDirectories=.\n",
        );
        write(user.join("__custom/bell.disabled"), "");
        write(user.join("__custom/complete.oga"), "");
        assert_eq!(theme_sound(&folders, "__custom", "bell"), None);
        assert_eq!(
            theme_sound(&folders, "__custom", "complete"),
            Some(user.join("__custom/complete.oga"))
        );
        assert_eq!(
            theme_sound(&folders, "__custom", "dialog-warning"),
            Some(system.join("freedesktop/stereo/dialog-warning.oga"))
        );
        assert_eq!(theme_sound(&folders, "__custom", "message"), None);
        let _ = std::fs::remove_dir_all(root);
    }
}
