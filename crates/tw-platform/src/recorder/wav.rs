//! The Recorder's files: 16-bit PCM WAV, written while the recording runs.
//!
//! The header has the sizes of what is written so far, renewed by
//! [`WavWriter::seal`], so that a file whose recording ended in a crash plays
//! up to the last seal. Players and the readers below also take a file whose
//! sizes were never written, and read its samples to the end.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The header this writer puts before the samples.
pub const HEADER_BYTES: u64 = 44;
/// The most samples a WAV file can hold: its sizes have 32 bits.
pub const MAX_DATA_BYTES: u64 = u32::MAX as u64 - (HEADER_BYTES - 8);

/// Writes 16-bit samples to a new WAV file.
pub struct WavWriter {
    file: BufWriter<File>,
    channels: u16,
    data_bytes: u64,
    /// The sizes in the header are those of `data_bytes`.
    sealed: bool,
    /// The samples the header counts.
    sealed_bytes: u64,
    /// A write failed: some of its samples may have reached the file, which
    /// may now end inside a frame. The writer takes no more then.
    failed: Option<io::ErrorKind>,
}

/// A file as the file system knows it, whatever its name: its device and
/// its inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId(u64, u64);

impl FileId {
    pub fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self(metadata.dev(), metadata.ino())
    }

    /// The file that `file` has open.
    pub fn of(file: &File) -> io::Result<Self> {
        file.metadata().map(|m| Self::from_metadata(&m))
    }

    /// What is at `path` now, without following a link.
    pub fn at(path: &Path) -> Option<Self> {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|m| Self::from_metadata(&m))
    }
}

/// Where the file that `file` has open is now, also once it was moved or
/// renamed. `None` once it was removed, or where the system does not tell.
pub fn location(file: &File) -> Option<PathBuf> {
    let fd = file.as_raw_fd();
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    // A removed file's link ends in " (deleted)", which names nothing.
    let id = FileId::of(file).ok()?;
    (FileId::at(&path) == Some(id)).then_some(path)
}

impl WavWriter {
    /// Creates the file at `path`, which must not exist yet.
    /// A file whose header cannot be written is removed again.
    pub fn create(path: &Path, rate: u32, channels: u16) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut writer = Self {
            file: BufWriter::with_capacity(256 * 1024, file),
            channels,
            data_bytes: 0,
            sealed: false,
            sealed_bytes: 0,
            failed: None,
        };
        let written = writer
            .file
            .write_all(&header(rate, channels, 0))
            .and_then(|()| writer.file.flush());
        if let Err(error) = written {
            // Only this file goes, not one that took its name since.
            let ours = writer.id().ok();
            drop(writer);
            if ours.is_some() && FileId::at(path) == ours {
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
        writer.sealed = true;
        Ok(writer)
    }

    /// Appends interleaved samples, whole frames only. Once a write failed,
    /// later ones fail too.
    pub fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(kind.into());
        }
        if samples.is_empty() {
            return Ok(());
        }
        let bytes = samples.len() as u64 * 2;
        if self.data_bytes + bytes > MAX_DATA_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "the recording is too long for a WAV file",
            ));
        }
        let mut buffer = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            buffer.extend_from_slice(&sample.to_le_bytes());
        }
        if let Err(error) = self.file.write_all(&buffer) {
            // More than the buffer holds goes to the file at once, so part
            // of it may be there although it is not counted.
            self.failed = Some(error.kind());
            return Err(error);
        }
        self.data_bytes += bytes;
        self.sealed = false;
        Ok(())
    }

    /// How many frames the file holds.
    pub fn frames(&self) -> u64 {
        self.data_bytes / self.block()
    }

    /// The bytes of a frame.
    fn block(&self) -> u64 {
        2 * u64::from(self.channels)
    }

    /// The file that is written, also once it was moved or renamed.
    pub fn id(&self) -> io::Result<FileId> {
        FileId::of(self.file.get_ref())
    }

    /// Where the file that is written is now, see [`location`].
    pub fn location(&self) -> Option<PathBuf> {
        location(self.file.get_ref())
    }

    /// Another handle on the file that is written, which stays open after
    /// [`WavWriter::finish`].
    pub fn handle(&self) -> io::Result<File> {
        self.file.get_ref().try_clone()
    }

    /// Writes out what is buffered and puts its sizes in the header.
    pub fn seal(&mut self) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(kind.into());
        }
        if self.sealed {
            return Ok(());
        }
        self.file.flush()?;
        let file = self.file.get_mut();
        write_sizes(file, self.data_bytes)?;
        file.seek(SeekFrom::End(0))?;
        self.sealed = true;
        self.sealed_bytes = self.data_bytes;
        Ok(())
    }

    /// Seals the file and waits until it is on the disk. Returns the frames
    /// that a player finds in the file, also when that failed or a write
    /// failed before: then the header counts the whole frames that reached
    /// the file, if it can still be written. Writing it takes no room on the
    /// disk, so it usually can.
    pub fn finish(mut self) -> (u64, io::Result<()>) {
        if let Some(kind) = self.failed {
            // What is still buffered continues what reached the file.
            let _ = self.file.flush();
            return (self.salvage(), Err(kind.into()));
        }
        match self.seal().and_then(|()| self.file.get_ref().sync_all()) {
            Ok(()) => (self.frames(), Ok(())),
            Err(error) => (self.salvage(), Err(error)),
        }
    }

    /// After a write failed: what reached the file. The samples that could
    /// not be written out are dropped.
    fn salvage(self) -> u64 {
        let block = self.block();
        let sealed = self.sealed_bytes;
        let (mut file, _unwritten) = self.file.into_parts();
        let Ok(length) = file.metadata().map(|m| m.len()) else {
            return sealed / block;
        };
        let reached = length.saturating_sub(HEADER_BYTES).min(MAX_DATA_BYTES);
        let whole = reached / block * block;
        if write_sizes(&mut file, whole)
            .and_then(|()| file.sync_all())
            .is_ok()
        {
            return whole / block;
        }
        // The header stays as it was; players count as `read_info` does.
        let counted = if sealed == 0 || sealed > reached {
            reached
        } else {
            sealed
        };
        counted / block
    }
}

/// Puts the sizes of `data_bytes` of samples in the header.
fn write_sizes(file: &mut File, data_bytes: u64) -> io::Result<()> {
    let data = data_bytes.min(MAX_DATA_BYTES) as u32;
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&(data + (HEADER_BYTES as u32 - 8)).to_le_bytes())?;
    file.seek(SeekFrom::Start(HEADER_BYTES - 4))?;
    file.write_all(&data.to_le_bytes())
}

/// The header of a PCM file with `data_bytes` of samples.
fn header(rate: u32, channels: u16, data_bytes: u32) -> [u8; HEADER_BYTES as usize] {
    let block = channels * 2;
    let mut header = [0u8; HEADER_BYTES as usize];
    let parts: [&[u8]; 13] = [
        b"RIFF",
        &(data_bytes + (HEADER_BYTES as u32 - 8)).to_le_bytes(),
        b"WAVE",
        b"fmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &channels.to_le_bytes(),
        &rate.to_le_bytes(),
        &(rate * u32::from(block)).to_le_bytes(),
        &block.to_le_bytes(),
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

/// What the header of a WAV file says about its samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavInfo {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    /// The bytes of samples. A file whose header says none or more than it
    /// holds counts its samples to the end, as players do.
    pub data_bytes: u64,
}

impl WavInfo {
    /// The length in seconds.
    pub fn seconds(&self) -> f64 {
        let frame = u64::from(self.channels) * u64::from(self.bits.div_ceil(8));
        if frame == 0 || self.rate == 0 {
            return 0.0;
        }
        (self.data_bytes / frame) as f64 / f64::from(self.rate)
    }
}

/// Reads the header of the WAV file at `path`.
pub fn read_info(path: &Path) -> io::Result<WavInfo> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff)?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(invalid("not a WAV file"));
    }
    let mut format = None;
    let mut at = 12;
    while at + 8 <= length {
        file.seek(SeekFrom::Start(at))?;
        let mut chunk = [0u8; 8];
        file.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let body = at + 8;
        match &chunk[0..4] {
            b"fmt " if size >= 16 => {
                let mut fmt = [0u8; 16];
                file.read_exact(&mut fmt)?;
                format = Some((
                    u16::from_le_bytes([fmt[2], fmt[3]]),
                    u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]),
                    u16::from_le_bytes([fmt[14], fmt[15]]),
                ));
            }
            b"data" => {
                let (channels, rate, bits) = format.ok_or_else(|| invalid("no format"))?;
                let rest = length - body;
                let data_bytes = if size == 0 || size > rest { rest } else { size };
                return Ok(WavInfo {
                    rate,
                    channels,
                    bits,
                    data_bytes,
                });
            }
            _ => {}
        }
        at = body + size + size % 2;
    }
    Err(invalid("no samples"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-wav-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("take.wav")
    }

    #[test]
    fn a_written_file_has_its_sizes_and_samples() {
        let path = temp("written");
        let mut writer = WavWriter::create(&path, 48_000, 2).unwrap();
        writer.write(&[1, -1, 2, -2]).unwrap();
        assert_eq!(writer.frames(), 2);
        writer.write(&[i16::MAX, i16::MIN]).unwrap();
        let (frames, finished) = writer.finish();
        finished.unwrap();
        assert_eq!(frames, 3);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 44 + 12);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 12);
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(
            u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
            192_000
        );
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 12);
        assert_eq!(&bytes[44..46], &1i16.to_le_bytes());
        assert_eq!(&bytes[54..56], &i16::MIN.to_le_bytes());
        let info = read_info(&path).unwrap();
        assert_eq!((info.rate, info.channels, info.bits), (48_000, 2, 16));
        assert_eq!(info.data_bytes, 12);
        assert!((info.seconds() - 3.0 / 48_000.0).abs() < 1e-9);
    }

    #[test]
    fn a_file_is_never_overwritten() {
        let path = temp("taken");
        std::fs::write(&path, b"mine").unwrap();
        assert!(WavWriter::create(&path, 48_000, 2).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }

    #[test]
    fn an_unsealed_file_counts_its_samples_to_the_end() {
        let path = temp("unsealed");
        let mut writer = WavWriter::create(&path, 48_000, 2).unwrap();
        writer.write(&[0; 96_000]).unwrap();
        // Buffered and then written out, as a crash after a flush leaves it.
        writer.file.flush().unwrap();
        drop(writer);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 0);
        let info = read_info(&path).unwrap();
        assert_eq!(info.data_bytes, 192_000);
        assert!((info.seconds() - 1.0).abs() < 1e-9);
    }

    /// Runs in a child of the tests, see the test below: writes `samples`
    /// samples at once when the file size limit lets through less, as onto
    /// a full disk.
    fn write_past_the_limit(path: &Path, samples: usize) {
        // The limit holds for the whole process, so it is set in a child of
        // its own; the signal for a write past it would end the child.
        let limit = libc::rlimit {
            rlim_cur: HEADER_BYTES + 100_002,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: plain system calls on the child's own process.
        unsafe {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
        }
        let mut writer = WavWriter::create(path, 48_000, 2).unwrap();
        let wrote = writer.write(&vec![7; samples]);
        // What fits in the buffer fails only once it is written out; more
        // goes to the file at once and fails there, after part of it.
        let buffered = samples * 2 <= 256 * 1024;
        assert_eq!(wrote.is_ok(), buffered);
        if !buffered {
            // The writer takes no more after that.
            assert!(writer.write(&[1, 1]).is_err());
            assert!(writer.seal().is_err());
        }
        let (frames, finished) = writer.finish();
        assert!(finished.is_err());
        // 100,002 bytes reached the file: 25,000 frames and half of one.
        assert_eq!(frames, 25_000);
    }

    #[test]
    fn a_failed_write_keeps_what_reached_the_file() {
        if let Some(path) = std::env::var_os("TW_WAV_LIMITED") {
            let samples = std::env::var("TW_WAV_SAMPLES").unwrap().parse().unwrap();
            write_past_the_limit(Path::new(&path), samples);
            return;
        }
        // Within the buffer, as a tick's frames are, and more than it
        // holds, as what came while the file could not be written.
        for samples in [96_000, 192_000] {
            let path = temp(&format!("limited-{samples}"));
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "recorder::wav::tests::a_failed_write_keeps_what_reached_the_file",
                    "--test-threads=1",
                ])
                .env("TW_WAV_LIMITED", &path)
                .env("TW_WAV_SAMPLES", samples.to_string())
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{samples}: {}",
                String::from_utf8_lossy(&child.stdout)
            );
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(bytes.len() as u64, HEADER_BYTES + 100_002);
            // The header counts the whole frames.
            assert_eq!(
                u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
                100_000
            );
            assert_eq!(
                u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
                100_000 + 36
            );
            assert_eq!(read_info(&path).unwrap().data_bytes, 100_000);
        }
    }

    #[test]
    fn a_file_whose_header_cannot_be_written_goes() {
        if let Some(path) = std::env::var_os("TW_WAV_HEADER_LIMITED") {
            // In a child, as the limit holds for the whole process: less
            // than a header fits, as on a full disk.
            let limit = libc::rlimit {
                rlim_cur: 10,
                rlim_max: libc::RLIM_INFINITY,
            };
            // SAFETY: plain system calls on the child's own process.
            unsafe {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
            }
            let path = Path::new(&path);
            assert!(WavWriter::create(path, 48_000, 2).is_err());
            assert!(!path.exists());
            return;
        }
        let path = temp("header-limited");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recorder::wav::tests::a_file_whose_header_cannot_be_written_goes",
                "--test-threads=1",
            ])
            .env("TW_WAV_HEADER_LIMITED", &path)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        assert!(!path.exists());
    }

    #[test]
    fn a_file_is_known_by_its_id_under_any_name() {
        let path = temp("id");
        let writer = WavWriter::create(&path, 48_000, 2).unwrap();
        let id = writer.id().unwrap();
        assert_eq!(FileId::at(&path), Some(id));
        let moved = path.with_file_name("moved.wav");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, b"another").unwrap();
        assert_eq!(FileId::at(&moved), Some(id));
        assert_ne!(FileId::at(&path), Some(id));
        assert_eq!(writer.location(), Some(moved.clone()));
        std::fs::remove_file(&moved).unwrap();
        assert_eq!(writer.location(), None);
        drop(writer);
    }

    #[test]
    fn other_files_are_refused() {
        let path = temp("other");
        std::fs::write(&path, b"ID3\x04 not a wave file").unwrap();
        assert!(read_info(&path).is_err());
    }
}
