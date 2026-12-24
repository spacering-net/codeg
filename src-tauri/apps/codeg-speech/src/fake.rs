//! The stand-in engine: it speaks the protocol, "hears" how many samples it
//! was given, and fails on demand. For the tests of everything around the
//! engine.
//!
//! `CODEG_SPEECH_FAKE` names what goes wrong, `CODEG_SPEECH_FAKE_TEXT` the
//! text to answer instead of `heard <samples> samples`. An utterance without
//! audio has no text, as in the real one.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use codeg_protocol::speech::{
    read_frame, write_frame, BackendChoice, EngineKind, SpeechErrorCode, SpeechEvent,
    SpeechRequest, SAMPLE_RATE,
};

pub const FAULT_ENV: &str = "CODEG_SPEECH_FAKE";
pub const TEXT_ENV: &str = "CODEG_SPEECH_FAKE_TEXT";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// `crash-gpu`: dies loading, unless told to use the CPU.
    CrashGpu,
    /// `hang-load`: never answers the load.
    HangLoad,
    /// `bad-model`: says the model does not load.
    BadModel,
    /// `out-of-memory`: says there is no memory for the model.
    OutOfMemory,
    /// `crash-finish`: dies on the first `finish`.
    CrashFinish,
    /// `crash-finish-gpu`: the same, unless told to use the CPU.
    CrashFinishGpu,
    /// `hang-finish`: never answers a `finish`.
    HangFinish,
    /// `fail-finish`: answers every `finish` with an error.
    FailFinish,
}

impl Fault {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "crash-gpu" => Self::CrashGpu,
            "hang-load" => Self::HangLoad,
            "bad-model" => Self::BadModel,
            "out-of-memory" => Self::OutOfMemory,
            "crash-finish" => Self::CrashFinish,
            "crash-finish-gpu" => Self::CrashFinishGpu,
            "hang-finish" => Self::HangFinish,
            "fail-finish" => Self::FailFinish,
            _ => return None,
        })
    }
}

/// What a run ends in, for `main` to turn into an exit.
pub fn run(reader: impl Read, writer: impl Write) -> io::Result<()> {
    let fault = std::env::var(FAULT_ENV)
        .ok()
        .and_then(|name| Fault::parse(&name));
    serve(reader, writer, fault, std::env::var(TEXT_ENV).ok())
}

struct Utterance {
    samples: usize,
    live: bool,
    language: Option<String>,
}

fn crash() -> io::Error {
    io::Error::other("the crash the test asked for")
}

pub fn serve(
    mut reader: impl Read,
    mut writer: impl Write,
    fault: Option<Fault>,
    text: Option<String>,
) -> io::Result<()> {
    let mut open: HashMap<String, Utterance> = HashMap::new();
    let mut cpu = false;
    let heard = |samples: usize| match &text {
        _ if samples == 0 => String::new(),
        Some(text) => text.clone(),
        None => format!("heard {samples} samples"),
    };
    while let Some((request, audio)) = read_frame::<SpeechRequest>(&mut reader)? {
        let event = match request {
            SpeechRequest::Load { backend, .. } => {
                cpu = backend == BackendChoice::Cpu;
                let failed = |code, message: &str| SpeechEvent::Error {
                    id: None,
                    code,
                    message: message.into(),
                };
                match fault {
                    Some(Fault::CrashGpu) if !cpu => return Err(crash()),
                    Some(Fault::HangLoad) => continue,
                    Some(Fault::BadModel) => {
                        let event = failed(SpeechErrorCode::ModelLoad, "bad model");
                        return write_frame(&mut writer, &event, &[]);
                    }
                    Some(Fault::OutOfMemory) => {
                        let event = failed(SpeechErrorCode::OutOfMemory, "no memory");
                        return write_frame(&mut writer, &event, &[]);
                    }
                    _ => {}
                }
                write_frame(&mut writer, &SpeechEvent::Progress { id: None }, &[])?;
                Some(SpeechEvent::Ready {
                    engine: EngineKind::Fake,
                    version: env!("CARGO_PKG_VERSION").into(),
                    backend: if cpu { "cpu" } else { "fake-gpu" }.into(),
                    load_ms: 0,
                    hotwords: true,
                })
            }
            SpeechRequest::Start {
                id, language, live, ..
            } => {
                let utterance = Utterance {
                    samples: 0,
                    live,
                    language,
                };
                open.insert(id, utterance);
                None
            }
            SpeechRequest::Audio { id } => open.get_mut(&id).and_then(|utterance| {
                let before = utterance.samples / SAMPLE_RATE;
                utterance.samples += audio.len();
                // One update for every second that filled up.
                (utterance.live && utterance.samples / SAMPLE_RATE > before).then(|| {
                    SpeechEvent::Partial {
                        id,
                        stable: String::new(),
                        tail: heard(utterance.samples),
                    }
                })
            }),
            SpeechRequest::Finish { id } => match fault {
                Some(Fault::CrashFinish) => return Err(crash()),
                Some(Fault::CrashFinishGpu) if !cpu => return Err(crash()),
                Some(Fault::HangFinish) => None,
                Some(Fault::FailFinish) => Some(SpeechEvent::Error {
                    id: Some(id),
                    code: SpeechErrorCode::Failed,
                    message: "the failure the test asked for".into(),
                }),
                _ => open.remove(&id).map(|utterance| SpeechEvent::Final {
                    id,
                    text: heard(utterance.samples),
                    language: utterance.language,
                    cut_short: false,
                }),
            },
            SpeechRequest::Cancel { id } => {
                open.remove(&id);
                None
            }
        };
        if let Some(event) = event {
            write_frame(&mut writer, &event, &[])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn converse(requests: &[(SpeechRequest, Vec<i16>)], fault: Option<Fault>) -> Vec<SpeechEvent> {
        let mut input = Vec::new();
        for (request, audio) in requests {
            write_frame(&mut input, request, audio).unwrap();
        }
        let mut output = Vec::new();
        let _ = serve(input.as_slice(), &mut output, fault, None);
        let mut output = output.as_slice();
        let mut events = Vec::new();
        while let Some((event, _)) = read_frame(&mut output).unwrap() {
            events.push(event);
        }
        events
    }

    fn load(backend: BackendChoice) -> (SpeechRequest, Vec<i16>) {
        let request = SpeechRequest::Load {
            model_path: "m".into(),
            vad_path: None,
            backend,
            threads: 1,
        };
        (request, vec![])
    }

    #[test]
    fn it_hears_every_sample_it_was_given() {
        let id = || "u".to_string();
        let events = converse(
            &[
                load(BackendChoice::Auto),
                (
                    SpeechRequest::Start {
                        id: id(),
                        language: None,
                        hotwords: vec![],
                        live: true,
                    },
                    vec![],
                ),
                (SpeechRequest::Audio { id: id() }, vec![0; SAMPLE_RATE]),
                (SpeechRequest::Audio { id: id() }, vec![0; 5]),
                (SpeechRequest::Finish { id: id() }, vec![]),
            ],
            None,
        );
        assert!(matches!(events[1], SpeechEvent::Ready { .. }));
        assert!(matches!(events[2], SpeechEvent::Partial { .. }));
        assert_eq!(
            events[3],
            SpeechEvent::Final {
                id: id(),
                text: "heard 16005 samples".into(),
                language: None,
                cut_short: false,
            }
        );
    }

    #[test]
    fn it_hears_nothing_in_nothing() {
        let start = SpeechRequest::Start {
            id: "u".into(),
            language: None,
            hotwords: vec![],
            live: false,
        };
        let finish = SpeechRequest::Finish { id: "u".into() };
        let events = converse(&[(start, vec![]), (finish, vec![])], None);
        assert!(matches!(&events[..], [SpeechEvent::Final { text, .. }] if text.is_empty()));
    }

    #[test]
    fn a_graphics_card_crash_spares_the_cpu() {
        let fault = Some(Fault::CrashGpu);
        assert!(converse(&[load(BackendChoice::Auto)], fault).is_empty());
        assert_eq!(converse(&[load(BackendChoice::Cpu)], fault).len(), 2);
    }
}
