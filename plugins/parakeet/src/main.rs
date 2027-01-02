//! NVIDIA Parakeet TDT 0.6B v3 and Moondream's Parakeet Ultra (int8, for
//! sherpa-onnx) as a TypeWhisper plugin process.
//!
//! The plugin keeps its models in the data folder the host passes to `initialize`.
//! `models.download` fetches a model's files, checks their sizes and SHA-256,
//! and reports progress as `models.progress` notifications. Only one model is
//! loaded at a time.

mod chunks;
mod models;
mod segments;
mod unknown;

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use models::{MODELS, Model, ModelFile};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};
use tw_plugin_protocol::{Frame, PROTOCOL_VERSION, read_frame, write_frame};

const PLUGIN_ID: &str = "com.typewhisper.parakeet";
/// The 25 European languages of both models, as the Mac plugin lists them.
/// The models detect which one they hear and take no language.
const LANGUAGES: &[&str] = &[
    "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt",
    "pl", "pt", "ro", "sk", "sl", "es", "sv", "ru", "uk",
];

type RpcResult = Result<Value, (i64, String)>;

struct Plugin {
    data_dir: PathBuf,
    recognizer: Option<OfflineRecognizer>,
    pending: Option<(Value, Vec<f32>)>,
}

impl Plugin {
    fn model_dir(&self, model: &Model) -> PathBuf {
        self.data_dir.join("models").join(model.id)
    }

    fn installed(&self, model: &Model) -> bool {
        let dir = self.model_dir(model);
        model.files.iter().all(|f| dir.join(f.name).is_file())
    }

    fn recommended(&self) -> &'static Model {
        models::recommended(|model| self.installed(model))
    }

    /// The model named in `modelId`, or the recommended one when the host names
    /// none.
    fn requested_model(&self, params: &Value) -> Result<&'static Model, (i64, String)> {
        match params["modelId"].as_str() {
            Some(id) => models::find(id).ok_or((-32602, format!("unknown model {id}"))),
            None => Ok(self.recommended()),
        }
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
                let recommended = self.recommended().id;
                let models: Vec<Value> = MODELS
                    .iter()
                    .map(|m| {
                        json!({
                            "id": m.id,
                            "name": m.name,
                            "recommended": m.id == recommended,
                            "sizeBytes": m.size_bytes(),
                            "installed": self.installed(m)
                        })
                    })
                    .collect();
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "pluginId": PLUGIN_ID,
                    "capabilities": ["transcription"],
                    "supportedLanguages": LANGUAGES,
                    "acceptsLanguage": false,
                    "models": models
                }))
            }
            "models.download" => {
                let model = self.requested_model(params)?;
                // `force` replaces files that exist but do not load. The old files stay
                // until the new download has passed its checksums.
                let force = params["force"].as_bool().unwrap_or(false);
                if force || !self.installed(model) {
                    download_model(model, &self.data_dir, out)
                        .map_err(|e| (-32010, format!("Download failed: {e}")))?;
                }
                Ok(json!({"installed": self.installed(model)}))
            }
            "transcription.loadModel" => {
                let started = Instant::now();
                let model = self.requested_model(params)?;
                let dir = params["path"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.model_dir(model));
                let threads = params["threads"].as_i64().unwrap_or(4).clamp(1, 64) as i32;
                let options = session_options(&self.data_dir)
                    .inspect_err(|e| {
                        eprintln!("ONNX Runtime keeps its default memory options: {e}");
                    })
                    .ok();
                // Frees the memory of the previous model before the next one loads.
                self.recognizer = None;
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
                            tokens: unknown::resolve_tokens(segments::Token::list(
                                &result.tokens,
                                result.timestamps.as_deref(),
                                result.durations.as_deref(),
                            )),
                            text: unknown::resolve(result.text),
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

fn report_progress(model: &Model, out: &mut impl Write, received: u64) {
    let _ = notify(
        out,
        "models.progress",
        json!({"modelId": model.id, "receivedBytes": received, "totalBytes": model.size_bytes()}),
    );
}

/// The hidden folder the files are downloaded to before the model moves to its
/// place.
fn staging_path(model: &Model, models: &Path) -> PathBuf {
    models.join(format!(".{}.part", model.id))
}

/// Removes what earlier downloads of the model left in the models folder. A
/// plugin the host stopped during a download could not remove its own files. Up
/// to version 0.2.0 they were an archive and the folder it was unpacked into.
fn remove_leftovers(model: &Model, models: &Path) {
    let _ = fs::remove_dir_all(staging_path(model, models));
    let _ = fs::remove_file(models.join(format!(".{}.tar.bz2.part", model.id)));
    let _ = fs::remove_dir_all(models.join(format!(".{}.unpack", model.id)));
}

fn download_model(model: &Model, data_dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let models = data_dir.join("models");
    let staging = staging_path(model, &models);
    remove_leftovers(model, &models);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = fetch_model(model, &staging, &models.join(model.id), out);
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Downloads the model's files into `staging` and moves the folder to `target`
/// once all of them match. On an error `staging` may stay behind for the caller
/// to remove.
fn fetch_model(
    model: &Model,
    staging: &Path,
    target: &Path,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut progress = Progress::default();
    for file in &model.files {
        let response = ureq::get(&model.url(file))
            .call()
            .map_err(|e| e.to_string())?;
        let mut body = response.into_body().into_reader();
        save_file(model, file, &mut body, staging, &mut progress, out)?;
    }
    report_progress(model, out, progress.received);
    let _ = fs::remove_dir_all(target);
    fs::rename(staging, target).map_err(|e| e.to_string())
}

/// The bytes received of all files, and how many of them the host knows about.
#[derive(Default)]
struct Progress {
    received: u64,
    reported: u64,
}

/// Writes `body` to `folder` as `file`, one of the files of `model`, and checks
/// its size and checksum.
fn save_file(
    model: &Model,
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
        if progress.received - progress.reported >= model.size_bytes() / 100 {
            progress.reported = progress.received;
            report_progress(model, out, progress.received);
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
    fn a_request_names_its_model_or_gets_the_default() {
        let plugin = Plugin {
            data_dir: PathBuf::from("/nonexistent"),
            recognizer: None,
            pending: None,
        };
        let id = |params| plugin.requested_model(&params).map(|m| m.id);
        assert_eq!(
            id(json!({"modelId": "parakeet-tdt-0.6b-v3-int8"})),
            Ok("parakeet-tdt-0.6b-v3-int8")
        );
        assert_eq!(id(json!({})), Ok("parakeet-ultra-int8"));
        assert_eq!(
            id(json!({"modelId": "gone"})),
            Err((-32602, "unknown model gone".to_owned()))
        );
    }

    #[test]
    fn who_has_downloaded_v3_keeps_it() {
        let data_dir =
            std::env::temp_dir().join(format!("tw-parakeet-installed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data_dir);
        let mut plugin = Plugin {
            data_dir: data_dir.clone(),
            recognizer: None,
            pending: None,
        };
        // The IDs of the recommended model and of the downloaded ones.
        let listed = |plugin: &mut Plugin| {
            let params = json!({"protocolVersion": PROTOCOL_VERSION});
            let info = plugin
                .handle("initialize", &params, &mut Vec::new())
                .unwrap();
            let ids = |flag: &str| -> Vec<String> {
                let models = info["models"].as_array().unwrap().iter();
                models
                    .filter(|m| m[flag] == true)
                    .map(|m| m["id"].as_str().unwrap().to_owned())
                    .collect()
            };
            (ids("recommended"), ids("installed"))
        };
        let download = |plugin: &Plugin, model: &Model| {
            fs::create_dir_all(plugin.model_dir(model)).unwrap();
            for file in &model.files {
                assert!(!plugin.installed(model));
                fs::write(plugin.model_dir(model).join(file.name), b"x").unwrap();
            }
        };
        let [ultra, v3] = &MODELS;
        let ids = |models: &[&Model]| models.iter().map(|m| m.id.to_owned()).collect::<Vec<_>>();

        assert_eq!(listed(&mut plugin), (ids(&[ultra]), ids(&[])));
        download(&plugin, v3);
        assert_eq!(listed(&mut plugin), (ids(&[v3]), ids(&[v3])));
        download(&plugin, ultra);
        assert_eq!(listed(&mut plugin), (ids(&[v3]), ids(&[ultra, v3])));
        fs::remove_dir_all(plugin.model_dir(v3)).unwrap();
        assert_eq!(listed(&mut plugin), (ids(&[ultra]), ids(&[ultra])));
        fs::remove_dir_all(&data_dir).unwrap();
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
        let mut save = |mut body: &[u8]| {
            let model = &MODELS[0];
            save_file(
                model,
                &file,
                &mut body,
                &folder,
                &mut progress,
                &mut Vec::new(),
            )
        };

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
        let model = models::find("parakeet-tdt-0.6b-v3-int8").unwrap();
        let ultra = models::find("parakeet-ultra-int8").unwrap();
        let models =
            std::env::temp_dir().join(format!("tw-parakeet-leftovers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&models);
        let archive = models.join(".parakeet-tdt-0.6b-v3-int8.tar.bz2.part");
        let unpacked = models.join(".parakeet-tdt-0.6b-v3-int8.unpack");
        for folder in [
            &staging_path(model, &models),
            &unpacked,
            &models.join(model.id),
            &staging_path(ultra, &models),
        ] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("tokens.txt"), b"x").unwrap();
        }
        fs::write(&archive, b"x").unwrap();

        remove_leftovers(model, &models);

        assert!(!staging_path(model, &models).exists() && !archive.exists() && !unpacked.exists());
        assert!(models.join(model.id).join("tokens.txt").is_file());
        assert!(staging_path(ultra, &models).join("tokens.txt").is_file());
        // A folder that does not exist is no error.
        remove_leftovers(model, &models.join("missing"));
        let _ = fs::remove_dir_all(&models);
    }
}
