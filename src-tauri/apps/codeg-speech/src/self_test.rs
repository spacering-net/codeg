//! `--self-test`: one file through the whole program, protocol included.

use std::io::{self, PipeReader, PipeWriter};
use std::path::PathBuf;
use std::thread;

use codeg_protocol::speech::{
    read_frame, write_frame, BackendChoice, SpeechEvent, SpeechRequest, SAMPLE_RATE,
};

#[derive(Debug, PartialEq)]
pub struct Options {
    pub model: String,
    pub vad: Option<String>,
    pub wav: PathBuf,
    pub cpu: bool,
}

const USAGE: &str = "usage: codeg-speech --self-test --model <gguf> [--vad <gguf>] \
                     --wav <16 kHz mono 16-bit wav> [--cpu]";

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let (mut test, mut model, mut vad, mut wav, mut cpu) = (false, None, None, None, false);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().cloned().ok_or(USAGE);
            match arg.as_str() {
                "--self-test" => test = true,
                "--cpu" => cpu = true,
                "--model" => model = Some(value()?),
                "--vad" => vad = Some(value()?),
                "--wav" => wav = Some(value()?.into()),
                _ => return Err(USAGE.into()),
            }
        }
        match (test, model, wav) {
            (true, Some(model), Some(wav)) => Ok(Self {
                model,
                vad,
                wav,
                cpu,
            }),
            _ => Err(USAGE.into()),
        }
    }
}

/// Run `program` on the file and print what came out.
pub fn check(
    options: &Options,
    program: impl FnOnce(PipeReader, PipeWriter) -> io::Result<()> + Send + 'static,
) -> Result<(), String> {
    let wav = std::fs::read(&options.wav).map_err(|e| format!("{}: {e}", options.wav.display()))?;
    let audio = samples(&wav)?;
    let (ours, theirs) = (|| io::Result::Ok((io::pipe()?, io::pipe()?)))().map_err(text)?;
    let ((program_in, mut requests), (mut events, program_out)) = (ours, theirs);
    thread::spawn(move || program(program_in, program_out));

    let id = || "self-test".to_string();
    let load = SpeechRequest::Load {
        model_path: options.model.clone(),
        vad_path: options.vad.clone(),
        backend: match options.cpu {
            true => BackendChoice::Cpu,
            false => BackendChoice::Auto,
        },
        threads: 4,
    };
    let start = SpeechRequest::Start {
        id: id(),
        language: None,
        hotwords: Vec::new(),
        live: false,
    };
    let none: &[i16] = &[];
    for (request, audio) in [
        (load, none),
        (start, none),
        (SpeechRequest::Audio { id: id() }, &audio),
        (SpeechRequest::Finish { id: id() }, none),
    ] {
        write_frame(&mut requests, &request, audio).map_err(text)?;
    }
    while let Some((event, _)) = read_frame::<SpeechEvent>(&mut events).map_err(text)? {
        match event {
            SpeechEvent::Ready {
                backend,
                version,
                load_ms,
                ..
            } => println!("engine: {version}\nbackend: {backend}\nload: {load_ms} ms"),
            SpeechEvent::Final { text, .. } if text.is_empty() => {
                return Err("no text came out".into())
            }
            SpeechEvent::Final { text, .. } => {
                println!("text: {text}");
                return Ok(());
            }
            SpeechEvent::Error { code, message, .. } => {
                return Err(format!("{code:?}: {message}"));
            }
            SpeechEvent::Progress { .. } | SpeechEvent::Partial { .. } => {}
        }
    }
    Err("the engine ended without an answer".into())
}

fn text(error: io::Error) -> String {
    error.to_string()
}

/// The samples of a wav file, which must be what the protocol takes.
fn samples(wav: &[u8]) -> Result<Vec<i16>, String> {
    let chunks = wav
        .get(12..)
        .filter(|_| wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE");
    let mut rest = chunks.ok_or("not a wav file")?;
    let mut fits = false;
    while let Some((head, body)) = rest.split_at_checked(8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let chunk = &body[..size.min(body.len())];
        match &head[..4] {
            b"fmt " if chunk.len() >= 16 => {
                let number = |at: usize| u16::from_le_bytes([chunk[at], chunk[at + 1]]);
                let rate = u32::from(number(4)) | u32::from(number(6)) << 16;
                fits = (number(0), number(2), number(14)) == (1, 1, 16)
                    && rate as usize == SAMPLE_RATE;
            }
            b"data" if fits => return Ok(codeg_protocol::speech::samples_from_bytes(chunk)),
            b"data" => return Err("the wav file is not 16 kHz mono 16-bit".into()),
            _ => {}
        }
        // Chunks start at even places.
        rest = body.get(size + size % 2..).unwrap_or(&[]);
    }
    Err("no audio in the wav file".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{serve, Fault};

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_command_line_is_what_releases_call() {
        let options = Options::parse(&args("--self-test --model m --vad v --wav w --cpu"));
        let full = Options {
            model: "m".into(),
            vad: Some("v".into()),
            wav: "w".into(),
            cpu: true,
        };
        assert_eq!(options.unwrap(), full);
        assert!(Options::parse(&args("--self-test --wav w --model m")).is_ok());
        for wrong in [
            "--self-test --model m",
            "--model m --wav w",
            "--help",
            "--self-test --model",
        ] {
            assert!(Options::parse(&args(wrong)).is_err(), "{wrong}");
        }
    }

    fn wav(rate: u32) -> Vec<u8> {
        let mut wav = b"RIFF\0\0\0\0WAVEodd \x01\0\0\0x\0fmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(b"\x02\0\x10\0data\x04\0\0\0\x01\0\xff\xff");
        wav
    }

    #[test]
    fn it_passes_only_when_text_comes_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = Options {
            model: "m".into(),
            vad: None,
            wav: dir.path().join("a.wav"),
            cpu: false,
        };
        std::fs::write(&options.wav, wav(16_000)).unwrap();
        let run = |options: &Options, fault: Option<Fault>, text: &str| {
            let text = text.to_string();
            check(options, move |reader, writer| {
                serve(reader, writer, fault, Some(text))
            })
        };
        assert_eq!(run(&options, None, "hello"), Ok(()));
        assert!(run(&options, None, "").is_err());
        assert!(run(&options, Some(Fault::BadModel), "hello").is_err());
        assert!(run(&options, Some(Fault::CrashFinish), "hello").is_err());
        options.wav = dir.path().join("none.wav");
        assert!(run(&options, None, "hello").is_err());
    }

    #[test]
    fn a_wav_is_read_only_if_it_needs_no_conversion() {
        assert_eq!(samples(&wav(16_000)).unwrap(), [1, -1]);
        assert!(samples(&wav(44_100)).is_err());
        assert!(samples(b"RIFF").is_err());
        assert!(samples(&wav(16_000)[..40]).is_err());
    }
}
