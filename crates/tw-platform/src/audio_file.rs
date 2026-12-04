//! Audio files to transcribe, read as the engines take audio: mono samples
//! from -1 to 1 at [`SAMPLE_RATE`].
//!
//! WAV files are read here, in every sample format the macOS and Windows apps
//! write or accept. Other formats go through libsndfile, as the sounds in
//! [`crate::sound`] do: FLAC, Ogg Vorbis and Opus, and MP3 from libsndfile
//! 1.1 on. The audio is mixed down and resampled while it is read, so a long
//! file never sits in memory at its own rate.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use crate::audio::SAMPLE_RATE;
use crate::sound::SoundFile;

/// Frames read at a time.
const BLOCK_FRAMES: usize = 4096;
/// The bytes of a WAV format chunk that are read: those of the extensible
/// format, the longest. The size the file gives is not trusted.
const FORMAT_BYTES: usize = 40;

/// Reads the audio of `path` as mono samples at [`SAMPLE_RATE`].
pub fn read_for_transcription(path: &Path) -> Result<Vec<f32>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut head = [0u8; 12];
    let is_wav = read_full(&mut file, &mut head).map_err(|e| e.to_string())? == 12
        && &head[..4] == b"RIFF"
        && &head[8..] == b"WAVE";
    if is_wav {
        return read_wav(BufReader::with_capacity(1 << 16, file));
    }
    drop(file);
    read_with_sndfile(path)
}

/// Reads a WAV file after its first 12 bytes.
fn read_wav(mut reader: impl Read) -> Result<Vec<f32>, String> {
    let mut format: Option<WavFormat> = None;
    loop {
        let mut header = [0u8; 8];
        if read_full(&mut reader, &mut header).map_err(|e| e.to_string())? < 8 {
            return Err("the WAV file has no samples".into());
        }
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        match &header[..4] {
            b"fmt " => {
                let mut body = [0u8; FORMAT_BYTES];
                let body = &mut body[..FORMAT_BYTES.min(size as usize)];
                if read_full(&mut reader, body).map_err(|e| e.to_string())? < body.len() {
                    return Err("the WAV file is cut off".into());
                }
                format = Some(WavFormat::parse(body)?);
                let rest = u64::from(size) - body.len() as u64;
                skip(&mut reader, rest + u64::from(size % 2))?;
            }
            b"data" => {
                let format = format.ok_or("the WAV file has no format")?;
                // Files written while recording may give no size or a wrong
                // one; their samples run to the end of the file.
                let limit = if size == 0 || size == u32::MAX {
                    u64::MAX
                } else {
                    u64::from(size)
                };
                return format.convert(reader.take(limit));
            }
            _ => skip(&mut reader, u64::from(size) + u64::from(size % 2))?,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WavFormat {
    encoding: Encoding,
    channels: usize,
    rate: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Encoding {
    fn bytes(self) -> usize {
        match self {
            Encoding::U8 => 1,
            Encoding::I16 => 2,
            Encoding::I24 => 3,
            Encoding::I32 | Encoding::F32 => 4,
            Encoding::F64 => 8,
        }
    }

    fn sample(self, b: &[u8]) -> f32 {
        match self {
            Encoding::U8 => (f32::from(b[0]) - 128.0) / 128.0,
            Encoding::I16 => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0,
            Encoding::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            Encoding::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            Encoding::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Encoding::F64 => {
                f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32
            }
        }
    }
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

impl WavFormat {
    fn parse(body: &[u8]) -> Result<Self, String> {
        if body.len() < 16 {
            return Err("the WAV file has no format".into());
        }
        let field = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
        let mut code = field(0);
        // The extensible format names the real one at the start of its
        // subformat GUID.
        if code == WAVE_FORMAT_EXTENSIBLE && body.len() >= 26 {
            code = field(24);
        }
        let bits = field(14);
        let encoding = match (code, bits) {
            (WAVE_FORMAT_PCM, 8) => Encoding::U8,
            (WAVE_FORMAT_PCM, 16) => Encoding::I16,
            (WAVE_FORMAT_PCM, 24) => Encoding::I24,
            (WAVE_FORMAT_PCM, 32) => Encoding::I32,
            (WAVE_FORMAT_IEEE_FLOAT, 32) => Encoding::F32,
            (WAVE_FORMAT_IEEE_FLOAT, 64) => Encoding::F64,
            _ => return Err("unsupported WAV sample format".into()),
        };
        let channels = usize::from(field(2));
        let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
        if !(1..=64).contains(&channels) {
            return Err("unsupported number of channels".into());
        }
        if !(1000..=768_000).contains(&rate) {
            return Err("unsupported sample rate".into());
        }
        Ok(Self {
            encoding,
            channels,
            rate,
        })
    }

    fn convert(self, mut data: impl Read) -> Result<Vec<f32>, String> {
        let frame = self.encoding.bytes() * self.channels;
        let mut converter = Converter::new(self.channels, self.rate);
        let mut bytes = vec![0u8; frame * BLOCK_FRAMES];
        let mut samples = Vec::with_capacity(self.channels * BLOCK_FRAMES);
        loop {
            let read = read_full(&mut data, &mut bytes).map_err(|e| e.to_string())?;
            // A frame cut off at the end is dropped.
            let whole = read / frame * frame;
            samples.clear();
            samples.extend(
                bytes[..whole]
                    .chunks_exact(self.encoding.bytes())
                    .map(|b| self.encoding.sample(b)),
            );
            converter.push(&samples);
            if read < bytes.len() {
                return Ok(converter.finish());
            }
        }
    }
}

fn read_with_sndfile(path: &Path) -> Result<Vec<f32>, String> {
    let mut file = SoundFile::open(path)?;
    let mut converter = Converter::new(file.channels, file.rate);
    let mut buffer = vec![0f32; file.channels * BLOCK_FRAMES];
    loop {
        let frames = file.read(&mut buffer);
        if frames == 0 {
            return Ok(converter.finish());
        }
        converter.push(&buffer[..frames * file.channels]);
    }
}

/// Reads until `buffer` is full or the input ends; returns the bytes read.
fn read_full(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn skip(reader: &mut impl Read, bytes: u64) -> Result<(), String> {
    let skipped = io::copy(&mut reader.take(bytes), &mut io::sink()).map_err(|e| e.to_string())?;
    if skipped < bytes {
        return Err("the WAV file has no samples".into());
    }
    Ok(())
}

/// Mixes interleaved frames down to mono and resamples them to
/// [`SAMPLE_RATE`].
struct Converter {
    channels: usize,
    resampler: Resampler,
    mono: Vec<f32>,
    out: Vec<f32>,
}

impl Converter {
    fn new(channels: usize, rate: u32) -> Self {
        Self {
            channels: channels.max(1),
            resampler: Resampler::new(rate, SAMPLE_RATE),
            mono: Vec::new(),
            out: Vec::new(),
        }
    }

    fn push(&mut self, interleaved: &[f32]) {
        self.mono.clear();
        let scale = 1.0 / self.channels as f32;
        self.mono.extend(
            interleaved
                .chunks_exact(self.channels)
                .map(|frame| frame.iter().sum::<f32>() * scale),
        );
        self.resampler.push(&self.mono, &mut self.out);
    }

    fn finish(self) -> Vec<f32> {
        self.out
    }
}

/// Converts a stream of samples from one rate to another: an eighth-order
/// low-pass filter below the new Nyquist frequency when the rate goes down,
/// then linear interpolation. Plenty for speech, which carries little above
/// 4 kHz.
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// The input index of the next output sample, counted from the start.
    next: f64,
    /// The input index of the first sample of the next block.
    base: u64,
    /// The last sample of the previous block.
    previous: f32,
    filter: Option<[Biquad; 4]>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let filter = (to < from).then(|| {
            // An eighth-order Butterworth filter as four biquads.
            let cutoff = 0.45 * f64::from(to);
            [0.509_795_6, 0.601_344_9, 0.899_976_2, 2.562_915_4]
                .map(|q| Biquad::low_pass(f64::from(from), cutoff, q))
        });
        Self {
            step: f64::from(from) / f64::from(to),
            next: 0.0,
            base: 0,
            previous: 0.0,
            filter,
        }
    }

    /// Appends the output for the next `input` samples to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        let filtered;
        let input = match &mut self.filter {
            Some(stages) => {
                filtered = input
                    .iter()
                    .map(|&x| stages.iter_mut().fold(x, |x, stage| stage.process(x)))
                    .collect::<Vec<f32>>();
                &filtered[..]
            }
            None => input,
        };
        let first = self.base;
        let previous = self.previous;
        let last = first as f64 + (input.len() - 1) as f64;
        let sample = |index: u64| -> f32 {
            if index < first {
                previous
            } else {
                input[(index - first) as usize]
            }
        };
        while self.next <= last {
            let index = self.next.floor();
            let fraction = (self.next - index) as f32;
            let index = index as u64;
            let a = sample(index);
            let b = if (index as f64) < last {
                sample(index + 1)
            } else {
                a
            };
            out.push(a + (b - a) * fraction);
            self.next += self.step;
        }
        self.base += input.len() as u64;
        self.previous = input[input.len() - 1];
    }
}

/// One second-order section, transposed direct form II.
#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    /// The low-pass filter of the Audio EQ Cookbook.
    fn low_pass(rate: f64, cutoff: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * cutoff / rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - cos) / 2.0 / a0,
            b1: (1.0 - cos) / a0,
            b2: (1.0 - cos) / 2.0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let x = f64::from(x);
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(code: u16, bits: u16, channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        bytes.extend(b"fmt \x10\0\0\0");
        bytes.extend(code.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(b"LIST\x03\0\0\0abc\0");
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes
    }

    fn read(bytes: &[u8]) -> Result<Vec<f32>, String> {
        read_wav(&bytes[12..])
    }

    #[test]
    fn reads_16_bit_mono_at_the_engines_rate_as_it_is() {
        let data: Vec<u8> = [0i16, 16384, -16384, 32767]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let samples = read(&wav(1, 16, 1, 16_000, &data)).unwrap();
        assert_eq!(samples, [0.0, 0.5, -0.5, 32767.0 / 32768.0]);
    }

    #[test]
    fn mixes_stereo_down_and_reads_other_sample_formats() {
        // Left 1.0, right 0.0, as float.
        let data: Vec<u8> = [1.0f32, 0.0, 1.0, 0.0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(read(&wav(3, 32, 2, 16_000, &data)).unwrap(), [0.5, 0.5]);
        // 24-bit: half scale.
        let data = [0x00, 0x00, 0x40, 0x00, 0x00, 0xC0];
        assert_eq!(read(&wav(1, 24, 1, 16_000, &data)).unwrap(), [0.5, -0.5]);
        // 8-bit is unsigned.
        assert_eq!(
            read(&wav(1, 8, 1, 16_000, &[128, 192])).unwrap(),
            [0.0, 0.5]
        );
        let data: Vec<u8> = [0.25f64].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(read(&wav(3, 64, 1, 16_000, &data)).unwrap(), [0.25]);
    }

    #[test]
    fn reads_the_extensible_format() {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        bytes.extend(b"fmt \x28\0\0\0");
        bytes.extend(WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(16_000u32.to_le_bytes());
        bytes.extend([0; 6]);
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(22u16.to_le_bytes());
        bytes.extend([0; 6]);
        // The subformat GUID begins with the format code.
        bytes.extend(WAVE_FORMAT_PCM.to_le_bytes());
        bytes.extend([0; 14]);
        bytes.extend(b"data\x02\0\0\0");
        bytes.extend(16384i16.to_le_bytes());
        assert_eq!(read(&bytes).unwrap(), [0.5]);
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        assert!(read(&wav(2, 4, 1, 16_000, &[0; 4])).is_err());
        assert!(read(&wav(1, 16, 0, 16_000, &[0; 4])).is_err());
        assert!(read(&wav(1, 16, 1, 10, &[0; 4])).is_err());
        assert!(read(b"RIFF\0\0\0\0WAVE").is_err());
    }

    #[test]
    fn reads_only_the_format_fields_it_needs() {
        let data: Vec<u8> = [16384i16, -16384]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        // A format chunk with 2 extra bytes after its 16, and an odd one.
        let mut bytes = wav(1, 16, 1, 16_000, &data);
        bytes[16..20].copy_from_slice(&19u32.to_le_bytes());
        bytes.splice(36..36, [0u8; 4]);
        assert_eq!(read(&bytes).unwrap(), [0.5, -0.5]);
        // A size far beyond the file is not read into memory.
        let mut huge = wav(1, 16, 1, 16_000, &data);
        huge[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read(&huge).is_err());
    }

    #[test]
    fn reads_other_formats_through_libsndfile() {
        // A Sun AU file: 16-bit big-endian samples, mono, 16 kHz.
        let mut bytes = b".snd".to_vec();
        for field in [24u32, 8, 3, 16_000, 1] {
            bytes.extend(field.to_be_bytes());
        }
        for sample in [0i16, 16384, -16384, 16384] {
            bytes.extend(sample.to_be_bytes());
        }
        let path = std::env::temp_dir().join(format!("tw-audio-file-{}.au", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let samples = read_for_transcription(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(samples.unwrap(), [0.0, 0.5, -0.5, 0.5]);
    }

    #[test]
    fn reads_to_the_end_when_the_size_is_unknown() {
        let mut bytes = wav(1, 16, 1, 16_000, &[]);
        let at = bytes.len() - 4;
        bytes[at..].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend(16384i16.to_le_bytes());
        bytes.extend(16384i16.to_le_bytes());
        assert_eq!(read(&bytes).unwrap(), [0.5, 0.5]);
    }

    #[test]
    fn resamples_to_the_length_and_level_of_the_new_rate() {
        for from in [8_000, 22_050, 44_100, 48_000] {
            let mut resampler = Resampler::new(from, 16_000);
            let mut out = Vec::new();
            // A second of a constant level, in uneven blocks.
            let input = vec![0.5f32; from as usize];
            for block in input.chunks(1000 + from as usize / 7) {
                resampler.push(block, &mut out);
            }
            assert!(out.len().abs_diff(16_000) <= 1, "{from}: {}", out.len());
            // The filter settles within a few milliseconds.
            assert!(out[200..].iter().all(|s| (s - 0.5).abs() < 1e-3), "{from}");
        }
    }

    #[test]
    fn keeps_speech_and_removes_what_the_new_rate_cannot_carry() {
        let level = |frequency: f64| {
            let from = 48_000;
            let input: Vec<f32> = (0..from)
                .map(|i| {
                    (2.0 * std::f64::consts::PI * frequency * i as f64 / 48_000.0).sin() as f32
                })
                .collect();
            let mut out = Vec::new();
            Resampler::new(from, 16_000).push(&input, &mut out);
            out[1600..].iter().fold(0f32, |peak, s| peak.max(s.abs()))
        };
        assert!(level(1000.0) > 0.95);
        assert!(level(12_000.0) < 0.05);
    }
}
