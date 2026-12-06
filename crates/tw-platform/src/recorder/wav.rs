//! The Recorder's files: 16-bit PCM WAV, written while the recording runs.
//!
//! The header has the sizes of what is written so far, renewed by
//! [`WavWriter::seal`], so that a file whose recording ended in a crash plays
//! up to the last seal. Players and the readers below also take a file whose
//! sizes were never written, and read its samples to the end.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The header this writer puts before the samples.
const HEADER_BYTES: u64 = 44;
/// The most samples a WAV file can hold: its sizes have 32 bits.
pub const MAX_DATA_BYTES: u64 = u32::MAX as u64 - (HEADER_BYTES - 8);

/// Writes 16-bit samples to a new WAV file.
pub struct WavWriter {
    file: BufWriter<File>,
    channels: u16,
    data_bytes: u64,
    /// The sizes in the header are those of `data_bytes`.
    sealed: bool,
}

impl WavWriter {
    /// Creates the file at `path`, which must not exist yet.
    pub fn create(path: &Path, rate: u32, channels: u16) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut writer = Self {
            file: BufWriter::with_capacity(256 * 1024, file),
            channels,
            data_bytes: 0,
            sealed: false,
        };
        writer.file.write_all(&header(rate, channels, 0))?;
        writer.file.flush()?;
        writer.sealed = true;
        Ok(writer)
    }

    /// Appends interleaved samples, whole frames only.
    pub fn write(&mut self, samples: &[i16]) -> io::Result<()> {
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
        self.file.write_all(&buffer)?;
        self.data_bytes += bytes;
        self.sealed = false;
        Ok(())
    }

    /// How many frames the file holds.
    pub fn frames(&self) -> u64 {
        self.data_bytes / (2 * u64::from(self.channels))
    }

    /// Writes out what is buffered and puts its sizes in the header.
    pub fn seal(&mut self) -> io::Result<()> {
        if self.sealed {
            return Ok(());
        }
        self.file.flush()?;
        let file = self.file.get_mut();
        let data = self.data_bytes as u32;
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&(data + (HEADER_BYTES as u32 - 8)).to_le_bytes())?;
        file.seek(SeekFrom::Start(HEADER_BYTES - 4))?;
        file.write_all(&data.to_le_bytes())?;
        file.seek(SeekFrom::End(0))?;
        self.sealed = true;
        Ok(())
    }

    /// Seals the file and waits until it is on the disk.
    pub fn finish(mut self) -> io::Result<()> {
        self.seal()?;
        self.file.get_ref().sync_all()
    }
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
        writer.finish().unwrap();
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

    #[test]
    fn other_files_are_refused() {
        let path = temp("other");
        std::fs::write(&path, b"ID3\x04 not a wave file").unwrap();
        assert!(read_info(&path).is_err());
    }
}
