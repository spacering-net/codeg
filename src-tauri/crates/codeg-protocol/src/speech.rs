//! What codeg and its speech engine process (`codeg-speech`) say to each
//! other over the child's stdin and stdout.
//!
//! One frame is an 8-byte head — the JSON's length and the audio's length in
//! bytes, both little-endian `u32` — then the JSON (UTF-8), then the audio.
//! Audio is always 16 kHz mono signed 16-bit little-endian, and only a
//! [`SpeechRequest::Audio`] frame carries any.
//!
//! The child loads one model at a time and works on one utterance at a time,
//! in the order they were started; several may be open at once.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Samples per second of every audio byte in the voice feature.
pub const SAMPLE_RATE: usize = 16_000;

/// The head of a frame.
pub const FRAME_HEAD_LEN: usize = 8;

/// No frame is anywhere near these; a head that says so is garbage.
pub const MAX_JSON_LEN: usize = 4 * 1024 * 1024;
pub const MAX_AUDIO_LEN: usize = 32 * 1024 * 1024;

/// Codeg → the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SpeechRequest {
    /// Load a model. Once, first; the answer is [`SpeechEvent::Ready`] or an
    /// [`SpeechEvent::Error`] without an id.
    Load {
        model_path: String,
        /// The voice activity model, for finding pauses. Without it (or when
        /// it does not load) the quietest places are used.
        #[serde(default)]
        vad_path: Option<String>,
        backend: BackendChoice,
        threads: u32,
    },
    /// A new utterance. Its audio may follow at once, before `Ready`.
    Start {
        id: String,
        /// Lowercase ISO 639-1 (`zh`, `en`); `None` lets the model decide.
        #[serde(default)]
        language: Option<String>,
        /// Words the model should prefer, where it can.
        #[serde(default)]
        hotwords: Vec<String>,
        /// Send [`SpeechEvent::Partial`]s while audio comes in.
        live: bool,
    },
    /// The next piece of an utterance's audio, in this frame's audio part.
    Audio { id: String },
    /// No more audio: answer with [`SpeechEvent::Final`].
    Finish { id: String },
    /// Forget the utterance. Nothing more is sent for it.
    Cancel { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendChoice {
    /// The graphics card where there is one, else the CPU.
    Auto,
    Cpu,
}

/// The engine → codeg.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SpeechEvent {
    /// The model is loaded and warmed up.
    Ready {
        engine: EngineKind,
        /// Of the engine library.
        version: String,
        /// What it runs on, as the engine names it: `cpu`, `metal`, `vulkan`.
        backend: String,
        load_ms: u64,
        /// Whether the model takes [`SpeechRequest::Start`]'s `hotwords`.
        hotwords: bool,
    },
    /// Work is going on: loading (no `id`), or on this utterance. Sent at
    /// least every few seconds while the engine is busy, so that silence
    /// means it is stuck.
    Progress {
        #[serde(default)]
        id: Option<String>,
    },
    /// The utterance so far: `stable` no longer changes, `tail` may.
    Partial {
        id: String,
        stable: String,
        tail: String,
    },
    Final {
        id: String,
        text: String,
        /// What the model heard, when it says.
        #[serde(default)]
        language: Option<String>,
        /// The model gave up on a part of it: words may be missing.
        #[serde(default)]
        cut_short: bool,
    },
    /// The utterance failed, or without an `id` the whole engine did (it
    /// exits after that).
    Error {
        #[serde(default)]
        id: Option<String>,
        code: SpeechErrorCode,
        /// For the log.
        message: String,
    },
}

/// Which engine answered: the real one, or the stand-in that a build without
/// the `engine` feature has, for tests. A release never uses the stand-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Real,
    Fake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechErrorCode {
    /// The model file did not load.
    ModelLoad,
    OutOfMemory,
    /// Recognition itself failed.
    Failed,
}

/// A frame: `message`, and for audio its samples.
pub fn encode_frame(message: &impl Serialize, audio: &[i16]) -> io::Result<Vec<u8>> {
    let json = serde_json::to_vec(message).map_err(io::Error::other)?;
    let audio_len = std::mem::size_of_val(audio);
    if json.len() > MAX_JSON_LEN || audio_len > MAX_AUDIO_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "speech frame too large",
        ));
    }
    let mut frame = Vec::with_capacity(FRAME_HEAD_LEN + json.len() + audio_len);
    frame.extend_from_slice(&(json.len() as u32).to_le_bytes());
    frame.extend_from_slice(&(audio_len as u32).to_le_bytes());
    frame.extend_from_slice(&json);
    for sample in audio {
        frame.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(frame)
}

/// The lengths a frame's head names: JSON and audio, in bytes.
pub fn decode_head(head: [u8; FRAME_HEAD_LEN]) -> io::Result<(usize, usize)> {
    let json = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let audio = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if json == 0 || json > MAX_JSON_LEN || audio > MAX_AUDIO_LEN || !audio.is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad speech frame head: {json} + {audio} bytes"),
        ));
    }
    Ok((json, audio))
}

pub fn decode_json<T: DeserializeOwned>(json: &[u8]) -> io::Result<T> {
    serde_json::from_slice(json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Little-endian bytes as samples; a trailing odd byte is dropped.
pub fn samples_from_bytes(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect()
}

/// One frame from a blocking reader; `None` when it ended between frames.
pub fn read_frame<T: DeserializeOwned>(
    reader: &mut impl Read,
) -> io::Result<Option<(T, Vec<i16>)>> {
    let mut head = [0u8; FRAME_HEAD_LEN];
    let mut filled = 0;
    while filled < FRAME_HEAD_LEN {
        match reader.read(&mut head[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let (json_len, audio_len) = decode_head(head)?;
    let mut body = vec![0u8; json_len + audio_len];
    reader.read_exact(&mut body)?;
    let message = decode_json(&body[..json_len])?;
    Ok(Some((message, samples_from_bytes(&body[json_len..]))))
}

/// One frame to a blocking writer, flushed.
pub fn write_frame(
    writer: &mut impl Write,
    message: &impl Serialize,
    audio: &[i16],
) -> io::Result<()> {
    writer.write_all(&encode_frame(message, audio)?)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_the_pipe_and_end_cleanly() {
        let mut pipe = Vec::new();
        let start = SpeechRequest::Start {
            id: "u1".into(),
            language: Some("zh".into()),
            hotwords: vec!["worktree".into()],
            live: true,
        };
        write_frame(&mut pipe, &start, &[]).unwrap();
        let audio = SpeechRequest::Audio { id: "u1".into() };
        write_frame(&mut pipe, &audio, &[0, -1, i16::MIN, i16::MAX]).unwrap();

        let mut reader = pipe.as_slice();
        let (first, pcm) = read_frame::<SpeechRequest>(&mut reader).unwrap().unwrap();
        assert_eq!((first, pcm.len()), (start, 0));
        let (second, pcm) = read_frame::<SpeechRequest>(&mut reader).unwrap().unwrap();
        assert_eq!((second, pcm), (audio, vec![0, -1, i16::MIN, i16::MAX]));
        assert!(read_frame::<SpeechRequest>(&mut reader).unwrap().is_none());
    }

    #[test]
    fn a_cut_or_garbage_frame_is_an_error() {
        let frame = encode_frame(&SpeechRequest::Finish { id: "u1".into() }, &[]).unwrap();
        assert!(read_frame::<SpeechRequest>(&mut &frame[..5]).is_err());
        assert!(read_frame::<SpeechRequest>(&mut &frame[..frame.len() - 1]).is_err());
        assert!(decode_head([0xff; 8]).is_err());
        assert!(decode_head([0; 8]).is_err());
        assert!(decode_head([2, 0, 0, 0, 3, 0, 0, 0]).is_err());
    }

    #[test]
    fn the_wire_names_are_the_plans() {
        let json = serde_json::to_value(SpeechRequest::Load {
            model_path: "/m.gguf".into(),
            vad_path: None,
            backend: BackendChoice::Auto,
            threads: 4,
        })
        .unwrap();
        assert_eq!(json["type"], "load");
        assert_eq!(json["modelPath"], "/m.gguf");
        assert_eq!(json["backend"], "auto");
    }
}
