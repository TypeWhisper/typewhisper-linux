//! The models the plugin offers. The files of one model belong together: an
//! encoder does not fit the decoder and joiner of another one.

/// The default. It knows the same 25 languages as NVIDIA's model and makes fewer
/// errors in each of them, by its model card.
/// <https://huggingface.co/moondream/parakeet-ultra>
const MODEL_ULTRA: &str = "parakeet-ultra-int8";
/// NVIDIA's model, the only one up to version 0.2.1.
const MODEL_V3: &str = "parakeet-tdt-0.6b-v3-int8";

/// The files of NVIDIA's model come from this fixed commit of its repository, so
/// the sizes and SHA-256 values below describe the served files. The archive of
/// the same name in the sherpa-onnx releases is replaced in place when the export
/// changes.
/// <https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/tree/ed5d745623472f97cfc2e6c2916ee248798fc5a8>
const V3_FILES: &str = "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/ed5d745623472f97cfc2e6c2916ee248798fc5a8";
/// Moondream's retrained Parakeet TDT v3, quantized by TypeWhisper and kept in a
/// release of the Windows app's repository. Changed files get another release.
/// <https://github.com/TypeWhisper/typewhisper-win/releases/tag/model-parakeet-ultra-int8-v3>
const ULTRA_FILES: &str =
    "https://github.com/TypeWhisper/typewhisper-win/releases/download/model-parakeet-ultra-int8-v3";

pub struct Model {
    /// The macOS plugin's ID with `-int8`, so that a managed setting with the
    /// macOS ID names the model here too.
    pub id: &'static str,
    pub name: &'static str,
    /// The folder on the server that holds the files.
    source: &'static str,
    pub files: [ModelFile; 4],
}

pub struct ModelFile {
    pub name: &'static str,
    pub size_bytes: u64,
    pub sha256: &'static str,
}

impl Model {
    /// The size of the whole download.
    pub fn size_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size_bytes).sum()
    }

    pub fn url(&self, file: &ModelFile) -> String {
        format!("{}/{}", self.source, file.name)
    }
}

pub fn find(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

/// The model the host picks for a user who has chosen none, and the one for a
/// request that names none. Who has downloaded NVIDIA's model keeps it, even once
/// Ultra is there too, such as for files only.
pub fn recommended(installed: impl Fn(&Model) -> bool) -> &'static Model {
    let [ultra, v3] = &MODELS;
    if installed(v3) { v3 } else { ultra }
}

pub static MODELS: [Model; 2] = [
    Model {
        id: MODEL_ULTRA,
        name: "Parakeet Ultra 0.6B",
        source: ULTRA_FILES,
        files: [
            ModelFile {
                name: "encoder.int8.onnx",
                size_bytes: 652_512_405,
                sha256: "56e6e925decd84d1363d6a1495e17d86cea1b29bbafa720e1c24332fed96b8ca",
            },
            ModelFile {
                name: "decoder.int8.onnx",
                size_bytes: 11_845_274,
                sha256: "1fab98fe6c12aded87d2da66272cc9e148d0a0044ce3850a12fe56302ec4a922",
            },
            ModelFile {
                name: "joiner.int8.onnx",
                size_bytes: 6_355_277,
                sha256: "8a71aaccfdba3d451775507a889afd2257d2e754463fd81095a8c8f290f924c2",
            },
            ModelFile {
                name: "tokens.txt",
                size_bytes: 93_939,
                sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
            },
        ],
    },
    Model {
        id: MODEL_V3,
        name: "NVIDIA Parakeet TDT 0.6B v3",
        source: V3_FILES,
        files: [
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
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_the_pinned_files() {
        let [ultra, v3] = &MODELS;
        assert_eq!(
            v3.url(&v3.files[0]),
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/ed5d745623472f97cfc2e6c2916ee248798fc5a8/encoder.int8.onnx"
        );
        assert_eq!(
            ultra.url(&ultra.files[3]),
            "https://github.com/TypeWhisper/typewhisper-win/releases/download/model-parakeet-ultra-int8-v3/tokens.txt"
        );
        assert_eq!(ultra.size_bytes(), 670_806_895);
        for file in MODELS.iter().flat_map(|m| &m.files) {
            assert_eq!(file.sha256.len(), 64);
            assert!(file.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn ultra_is_the_default_unless_v3_is_downloaded() {
        let default = |downloaded: &[&str]| recommended(|m| downloaded.contains(&m.id)).id;
        assert_eq!(default(&[]), "parakeet-ultra-int8");
        assert_eq!(default(&[MODEL_ULTRA]), "parakeet-ultra-int8");
        assert_eq!(default(&[MODEL_V3]), "parakeet-tdt-0.6b-v3-int8");
        assert_eq!(
            default(&[MODEL_V3, MODEL_ULTRA]),
            "parakeet-tdt-0.6b-v3-int8"
        );
    }

    #[test]
    fn finds_a_model_by_its_id() {
        assert_eq!(
            find("parakeet-ultra-int8").unwrap().name,
            "Parakeet Ultra 0.6B"
        );
        assert!(find("parakeet-ultra").is_none());
    }
}
