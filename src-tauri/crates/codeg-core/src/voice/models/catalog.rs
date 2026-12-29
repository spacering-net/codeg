//! The models codeg offers, pinned to one revision each so that a download is
//! the file codeg was tried with. Sizes and checksums are those Hugging Face
//! lists for that revision.
//!
//! The ids are saved in the settings; a new file for a model keeps its id.

/// A file on Hugging Face, under `handy-computer`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Artifact {
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

impl Artifact {
    /// `source`: `https://huggingface.co` or a mirror laid out like it.
    pub fn url(&self, source: &str) -> String {
        format!(
            "{source}/handy-computer/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub artifact: Artifact,
    /// As the engine takes them, best first where one stands out.
    pub languages: &'static [&'static str],
    pub hotwords: bool,
    pub license: &'static str,
}

pub(super) const MODELS: &[Model] = &[
    Model {
        id: "cohere-transcribe-2-nano-q8",
        name: "Cohere Transcribe 2 Nano",
        artifact: Artifact {
            repo: "cohere-transcribe-2.0-nano-gguf",
            revision: "e964315c3683c5c767418452ccce0819f455ac11",
            file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
            size: 527_797_280,
            sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
        },
        languages: &[
            "en", "zh", "ja", "ko", "es", "de", "fr", "pt", "ar", "it", "nl", "pl", "el", "vi",
        ],
        hotwords: false,
        license: "Apache-2.0",
    },
    Model {
        id: "qwen3-asr-0.6b-q8",
        name: "Qwen3-ASR 0.6B",
        artifact: Artifact {
            repo: "Qwen3-ASR-0.6B-gguf",
            revision: "7e7c69a577fa2725dfedbe34b5e999336e30a19b",
            file: "Qwen3-ASR-0.6B-Q8_0.gguf",
            size: 850_423_456,
            sha256: "f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8",
        },
        // `fil` has no two-letter code the engine knows.
        languages: &[
            "zh", "en", "yue", "ja", "ko", "es", "de", "fr", "pt", "ar", "it", "ru", "nl", "pl",
            "tr", "vi", "th", "id", "ms", "fil", "hi", "fa", "sv", "da", "fi", "cs", "el", "ro",
            "hu", "mk",
        ],
        hotwords: true,
        license: "Apache-2.0",
    },
    Model {
        id: "sensevoice-small-q8",
        name: "SenseVoice Small",
        artifact: Artifact {
            repo: "SenseVoiceSmall-gguf",
            revision: "ff8f085a8fa2e5ccae0e849ef19ebc6dc18e608b",
            file: "SenseVoiceSmall-Q8_0.gguf",
            size: 252_684_608,
            sha256: "6c759ee4c9748c9b3f7a5a60ca74f0f7e685fb9d45d1378fce7cfd62f59adf29",
        },
        // It also takes `ko` and `yue`, but puts spaces between Korean words
        // where none belong and gets much Cantonese wrong.
        languages: &["zh", "en", "ja"],
        hotwords: false,
        license: "FunASR Model License",
    },
];

/// Finds the pauses, for every model. Not offered by itself.
pub(super) const VAD: Artifact = Artifact {
    repo: "silero-vad-v6.2-gguf",
    revision: "a9b2d61c20ae4ddf3644edb34969e8185a485448",
    file: "silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};
