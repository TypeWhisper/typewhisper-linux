//! NVIDIA Parakeet TDT 0.6B v3 (int8, sherpa-onnx export) as a TypeWhisper plugin process.
//!
//! The plugin keeps its model in the data folder the host passes to `initialize`.
//! `models.download` fetches the model's files, checks their sizes and SHA-256,
//! and reports progress as `models.progress` notifications.

mod chunks;
mod segments;

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};
use tw_plugin_protocol::{Frame, PROTOCOL_VERSION, read_frame, write_frame};

const PLUGIN_ID: &str = "com.typewhisper.parakeet";
const MODEL_ID: &str = "parakeet-tdt-0.6b-v3-int8";
/// Downloads use this fixed commit of the model repository, so the sizes and
/// SHA-256 values below describe the served files. The archive of the same name in
/// the sherpa-onnx releases is replaced in place when the export changes.
/// <https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/tree/ed5d745623472f97cfc2e6c2916ee248798fc5a8>
const MODEL_REPOSITORY: &str =
    "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
const MODEL_REVISION: &str = "ed5d745623472f97cfc2e6c2916ee248798fc5a8";
/// The 25 European languages of Parakeet TDT v3, as the Mac plugin lists them.
/// The model detects which one it hears and takes no language.
const LANGUAGES: &[&str] = &[
    "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt",
    "pl", "pt", "ro", "sk", "sl", "es", "sv", "ru", "uk",
];
const MODEL_FILES: &[ModelFile] = &[
    ModelFile {
        name: "encoder.int8.onnx",
        size_bytes: 652_282_294,
        sha256: "1afbe69c1ffdabee94755f42e4daf1d93549131a3da11356bda84fcef0f2c479",
    },
    ModelFile {
        name: "decoder.int8.onnx",
        size_bytes: 11_845_274,
        sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
    },
    ModelFile {
        name: "joiner.int8.onnx",
        size_bytes: 6_355_277,
        sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
    },
    ModelFile {
        name: "tokens.txt",
        size_bytes: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
];

struct ModelFile {
    name: &'static str,
    size_bytes: u64,
    sha256: &'static str,
}

impl ModelFile {
    fn url(&self) -> String {
        format!("{MODEL_REPOSITORY}/resolve/{MODEL_REVISION}/{}", self.name)
    }
}

/// The size of the whole download.
fn model_bytes() -> u64 {
    MODEL_FILES.iter().map(|f| f.size_bytes).sum()
}

type RpcResult = Result<Value, (i64, String)>;

struct Plugin {
    data_dir: PathBuf,
    recognizer: Option<OfflineRecognizer>,
    pending: Option<(Value, Vec<f32>)>,
}

impl Plugin {
    fn model_dir(&self) -> PathBuf {
        self.data_dir.join("models").join(MODEL_ID)
    }

    fn model_installed(&self) -> bool {
        MODEL_FILES
            .iter()
            .all(|f| self.model_dir().join(f.name).is_file())
    }

    fn handle(&mut self, method: &str, params: &Value, out: &mut impl Write) -> RpcResult {
        match method {
            "initialize" => {
                if params["protocolVersion"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
                    return Err((-32000, "unsupported protocol version".into()));
                }
                if let Some(dir) = params["dataDir"].as_str() {
                    self.data_dir = PathBuf::from(dir);
                }
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "pluginId": PLUGIN_ID,
                    "capabilities": ["transcription"],
                    "supportedLanguages": LANGUAGES,
                    "acceptsLanguage": false,
                    "models": [{
                        "id": MODEL_ID,
                        "name": "NVIDIA Parakeet TDT 0.6B v3",
                        "sizeBytes": model_bytes(),
                        "installed": self.model_installed()
                    }]
                }))
            }
            "models.download" => {
                // `force` replaces files that exist but do not load. The old files stay
                // until the new download has passed its checksums.
                let force = params["force"].as_bool().unwrap_or(false);
                if force || !self.model_installed() {
                    download_model(&self.data_dir, out)
                        .map_err(|e| (-32010, format!("Download failed: {e}")))?;
                }
                Ok(json!({"installed": self.model_installed()}))
            }
            "transcription.loadModel" => {
                let started = Instant::now();
                let dir = params["path"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.model_dir());
                let threads = params["threads"].as_i64().unwrap_or(4).clamp(1, 64) as i32;
                let options = session_options(&self.data_dir)
                    .inspect_err(|e| {
                        eprintln!("ONNX Runtime keeps its default memory options: {e}");
                    })
                    .ok();
                self.recognizer = load(&dir, options.as_deref(), threads);
                match self.recognizer {
                    Some(_) => Ok(json!({"loadMs": started.elapsed().as_millis() as u64})),
                    None => Err((
                        -32001,
                        "The model could not be loaded. Download it again.".into(),
                    )),
                }
            }
            "transcription.begin" => {
                self.pending = Some((params["requestId"].clone(), Vec::new()));
                Ok(json!({}))
            }
            "transcription.end" => {
                let recognizer = self
                    .recognizer
                    .as_ref()
                    .ok_or((-32002, "no model loaded".to_string()))?;
                let (request_id, samples) = self
                    .pending
                    .take()
                    .ok_or((-32003, "no open request".to_string()))?;
                let started = Instant::now();
                let (text, segments) = chunks::transcribe(&samples, |chunk| {
                    let stream = recognizer.create_stream();
                    stream.accept_waveform(16_000, chunk);
                    recognizer.decode(&stream);
                    stream
                        .get_result()
                        .map(|result| chunks::Recognized {
                            tokens: segments::Token::list(
                                &result.tokens,
                                result.timestamps.as_deref(),
                                result.durations.as_deref(),
                            ),
                            text: result.text,
                        })
                        .unwrap_or_default()
                });
                Ok(json!({
                    "requestId": request_id,
                    "text": text.trim(),
                    "segments": segments,
                    "audioMs": samples.len() as u64 * 1000 / 16_000,
                    "decodeMs": started.elapsed().as_millis() as u64
                }))
            }
            "shutdown" => Ok(json!({})),
            other => Err((-32601, format!("unknown method {other}"))),
        }
    }
}

/// The ONNX Runtime session options, in the format sherpa-onnx reads from
/// the file that its provider string names.
///
/// Without the CPU memory arena, the memory of a chunk goes back once the
/// chunk is decoded. With it, ONNX Runtime kept that memory until the model
/// was unloaded, and took about as much again for the second chunk of a
/// long recording: 6.5 GiB for 20 minutes of speech, where one chunk of
/// 300 s needs about 4 GiB. Without the memory pattern, a chunk takes its
/// memory as it goes rather than the most it needed before for its whole
/// run.
const SESSION_OPTIONS: &str = "EnableCpuMemArena=0\nEnableMemPattern=0\n";
const SESSION_OPTIONS_FILE: &str = "onnxruntime-session.conf";

/// Writes [`SESSION_OPTIONS`] to the data folder, unless the file there
/// already holds them, and returns its path. sherpa-onnx ends the process
/// when it cannot read the file, so a path that it would trim or that is
/// not UTF-8 is refused.
fn session_options(data_dir: &Path) -> io::Result<String> {
    let path = data_dir.join(SESSION_OPTIONS_FILE);
    let name = path
        .to_str()
        .filter(|name| name.trim() == *name)
        .ok_or_else(|| io::Error::other("sherpa-onnx cannot take the data folder's path"))?
        .to_owned();
    if fs::read_to_string(&path).ok().as_deref() != Some(SESSION_OPTIONS) {
        // Written beside it and moved in place, so that another plugin
        // process loading meanwhile never reads half a file.
        fs::create_dir_all(data_dir)?;
        let part = data_dir.join(format!(".{SESSION_OPTIONS_FILE}.{}", std::process::id()));
        fs::write(&part, SESSION_OPTIONS)?;
        fs::rename(&part, &path)?;
    }
    Ok(name)
}

fn load(model_dir: &Path, options: Option<&str>, threads: i32) -> Option<OfflineRecognizer> {
    let file = |name: &str| Some(model_dir.join(name).to_string_lossy().into_owned());
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.transducer = OfflineTransducerModelConfig {
        encoder: file("encoder.int8.onnx"),
        decoder: file("decoder.int8.onnx"),
        joiner: file("joiner.int8.onnx"),
    };
    config.model_config.tokens = file("tokens.txt");
    config.model_config.model_type = Some("nemo_transducer".into());
    config.model_config.num_threads = threads;
    config.model_config.provider = options.map(|file| format!("cpu:{file}"));
    OfflineRecognizer::create(&config)
}

fn notify(out: &mut impl Write, method: &str, params: Value) -> io::Result<()> {
    write_frame(
        out,
        &Frame::Json(json!({"jsonrpc": "2.0", "method": method, "params": params})),
    )
}

fn report_progress(out: &mut impl Write, received: u64) {
    let _ = notify(
        out,
        "models.progress",
        json!({"modelId": MODEL_ID, "receivedBytes": received, "totalBytes": model_bytes()}),
    );
}

/// The hidden folder the files are downloaded to before the model moves to its
/// place.
fn staging_path(models: &Path) -> PathBuf {
    models.join(format!(".{MODEL_ID}.part"))
}

/// Removes what earlier downloads left in the models folder. A plugin the host
/// stopped during a download could not remove its own files. Up to version 0.2.0
/// they were an archive and the folder it was unpacked into.
fn remove_leftovers(models: &Path) {
    let _ = fs::remove_dir_all(staging_path(models));
    let _ = fs::remove_file(models.join(format!(".{MODEL_ID}.tar.bz2.part")));
    let _ = fs::remove_dir_all(models.join(format!(".{MODEL_ID}.unpack")));
}

fn download_model(data_dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let models = data_dir.join("models");
    let staging = staging_path(&models);
    remove_leftovers(&models);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = fetch_model(&staging, &models.join(MODEL_ID), out);
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Downloads the model's files into `staging` and moves the folder to `target`
/// once all of them match. On an error `staging` may stay behind for the caller
/// to remove.
fn fetch_model(staging: &Path, target: &Path, out: &mut impl Write) -> Result<(), String> {
    let mut progress = Progress::default();
    for file in MODEL_FILES {
        let response = ureq::get(&file.url()).call().map_err(|e| e.to_string())?;
        let mut body = response.into_body().into_reader();
        save_file(file, &mut body, staging, &mut progress, out)?;
    }
    report_progress(out, progress.received);
    let _ = fs::remove_dir_all(target);
    fs::rename(staging, target).map_err(|e| e.to_string())
}

/// The bytes received of all files, and how many of them the host knows about.
#[derive(Default)]
struct Progress {
    received: u64,
    reported: u64,
}

/// Writes `body` to `file`'s name in `folder` and checks its size and checksum.
fn save_file(
    file: &ModelFile,
    body: &mut impl Read,
    folder: &Path,
    progress: &mut Progress,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut target = fs::File::create(folder.join(file.name)).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut received = 0u64;
    loop {
        let n = body.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > file.size_bytes {
            break;
        }
        hasher.update(&buffer[..n]);
        target.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        progress.received += n as u64;
        if progress.received - progress.reported >= model_bytes() / 100 {
            progress.reported = progress.received;
            report_progress(out, progress.received);
        }
    }
    target.sync_all().map_err(|e| e.to_string())?;
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if received != file.size_bytes || digest != file.sha256 {
        return Err(format!(
            "{} does not match the expected checksum",
            file.name
        ));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut plugin = Plugin {
        data_dir: PathBuf::from("."),
        recognizer: None,
        pending: None,
    };

    while let Some(frame) = read_frame(&mut input)? {
        let message = match frame {
            Frame::Pcm(samples) => {
                if let Some((_, buffer)) = plugin.pending.as_mut() {
                    buffer.extend(samples);
                }
                continue;
            }
            Frame::Json(message) => message,
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let reply = match plugin.handle(&method, &params, &mut output) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, text)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": text}})
            }
        };
        write_frame(&mut output, &Frame::Json(reply))?;
        if method == "shutdown" {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_plugin_protocol::SpokenLanguages;

    #[test]
    fn lists_its_languages_and_takes_none() {
        let mut plugin = Plugin {
            data_dir: PathBuf::from("/nonexistent"),
            recognizer: None,
            pending: None,
        };
        let info = plugin
            .handle(
                "initialize",
                &json!({"protocolVersion": PROTOCOL_VERSION}),
                &mut Vec::new(),
            )
            .unwrap();
        let languages = SpokenLanguages::from_json(&info);
        assert_eq!(languages.supported_languages.map(|l| l.len()), Some(25));
        assert!(!languages.accepts_language && !languages.supports_translation);
    }

    #[test]
    fn session_options_turn_the_memory_arena_and_pattern_off() {
        let root = std::env::temp_dir().join(format!("tw-parakeet-options-{}", std::process::id()));
        let data_dir = root.join("plugin-data");
        let file = data_dir.join(SESSION_OPTIONS_FILE);

        // The data folder need not exist yet.
        let name = session_options(&data_dir).unwrap();
        assert_eq!(Path::new(&name), file);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "EnableCpuMemArena=0\nEnableMemPattern=0\n"
        );

        // Other contents are replaced, and nothing else stays behind.
        fs::write(&file, "EnableCpuMemArena=1\n").unwrap();
        assert_eq!(session_options(&data_dir).unwrap(), name);
        assert_eq!(fs::read_to_string(&file).unwrap(), SESSION_OPTIONS);
        assert_eq!(fs::read_dir(&data_dir).unwrap().count(), 1);

        // A data folder that cannot be made leaves the default options.
        let blocked = root.join("blocked");
        fs::write(&blocked, "").unwrap();
        assert!(session_options(&blocked.join("plugin-data")).is_err());
        // sherpa-onnx would trim the space and read another file.
        assert!(session_options(Path::new(" data")).is_err());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn downloads_the_pinned_files() {
        assert_eq!(
            MODEL_FILES[0].url(),
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/ed5d745623472f97cfc2e6c2916ee248798fc5a8/encoder.int8.onnx"
        );
        for file in MODEL_FILES {
            assert_eq!(file.sha256.len(), 64);
            assert!(file.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn saves_only_a_file_with_the_expected_contents() {
        let folder = std::env::temp_dir().join(format!("tw-parakeet-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        // The SHA-256 of "abc".
        let file = ModelFile {
            name: "tokens.txt",
            size_bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let mut progress = Progress::default();
        let mut save =
            |mut body: &[u8]| save_file(&file, &mut body, &folder, &mut progress, &mut Vec::new());

        assert!(save(b"abc").is_ok());
        assert_eq!(fs::read(folder.join("tokens.txt")).unwrap(), b"abc");
        // Other contents, a file cut short and one that goes on.
        for body in [&b"abd"[..], b"ab", b"abcd"] {
            let error = save(body).unwrap_err();
            assert_eq!(error, "tokens.txt does not match the expected checksum");
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn removes_only_its_own_leftovers() {
        let models =
            std::env::temp_dir().join(format!("tw-parakeet-leftovers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&models);
        let archive = models.join(".parakeet-tdt-0.6b-v3-int8.tar.bz2.part");
        let unpacked = models.join(".parakeet-tdt-0.6b-v3-int8.unpack");
        for folder in [
            &staging_path(&models),
            &unpacked,
            &models.join(MODEL_ID),
            &models.join(".other.part"),
        ] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("tokens.txt"), b"x").unwrap();
        }
        fs::write(&archive, b"x").unwrap();

        remove_leftovers(&models);

        assert!(!staging_path(&models).exists() && !archive.exists() && !unpacked.exists());
        assert!(models.join(MODEL_ID).join("tokens.txt").is_file());
        assert!(models.join(".other.part").join("tokens.txt").is_file());
        // A folder that does not exist is no error.
        remove_leftovers(&models.join("missing"));
        let _ = fs::remove_dir_all(&models);
    }
}
