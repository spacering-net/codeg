//! The engine library (transcribe.cpp) behind [`crate::serve`].

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use codeg_protocol::speech::{BackendChoice, SpeechErrorCode, SAMPLE_RATE};
use transcribe_cpp::{
    init_backends_default, init_backends_with, init_logging, Backend, BackendMask, CancelToken,
    Error, Feature, Model, ModelOptions, RunOptions, Session, SessionOptions, TimestampKind,
    Transcript, VadSession, VadSessionOptions,
};

use crate::cut::FRAME;
use crate::self_test;
use crate::serve::{serve, Events, Failure, Heard, LoadRequest, Loaded, Recognizer, RunError, Vad};
use crate::text;

pub fn run(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
) -> io::Result<()> {
    // A thread that dies would leave the others waiting for it.
    std::panic::set_hook(Box::new(|panic| {
        eprintln!("codeg-speech: {panic}");
        leave(101);
    }));
    let events = Events::new(writer);
    listen_to_engine(events.clone());
    let token = CancelToken::new();
    let stop = {
        let token = token.clone();
        move |stop| if stop { token.cancel() } else { token.reset() }
    };
    let progress = events.clone();
    serve(reader, events, Arc::new(stop), move |request| {
        load(request, &token, &progress).map_err(failure)
    })
}

pub fn self_test(options: &self_test::Options) -> Result<(), String> {
    self_test::check(options, run)
}

/// End the process at once, without the clean-up other threads may be in the
/// way of: the engine cannot be interrupted, and tearing it down under a run
/// crashes.
pub fn leave(code: i32) -> ! {
    #[cfg(unix)]
    {
        extern "C" {
            fn _exit(code: i32) -> !;
        }
        // SAFETY: takes any code and never returns.
        unsafe { _exit(code) }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn TerminateProcess(process: *mut std::ffi::c_void, code: u32) -> i32;
        }
        // SAFETY: the pseudo handle of this process is always valid.
        unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::exit(code)
    }
}

/// The engine's log goes to stderr. Each line is also a sign of life where
/// nothing else is: the first time on a graphics card it compiles for a while,
/// and says so as it goes.
fn listen_to_engine(events: Arc<Events>) {
    struct Listener(OnceLock<Arc<Events>>);
    impl log::Log for Listener {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            if let Some(events) = self.0.get() {
                events.progress();
            }
            if record.level() <= log::Level::Info {
                let _ = writeln!(io::stderr(), "{}", record.args());
            }
        }
        fn flush(&self) {}
    }
    static LISTENER: Listener = Listener(OnceLock::new());
    if LISTENER.0.set(events).is_ok() && log::set_logger(&LISTENER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
        init_logging();
    }
}

fn load(request: &LoadRequest, token: &CancelToken, events: &Events) -> Result<Loaded, Error> {
    let backend = match request.backend {
        BackendChoice::Auto => {
            init_backends_default()?;
            Backend::Auto
        }
        BackendChoice::Cpu => {
            // Not even the graphics driver gets loaded.
            init_backends_with(None::<&Path>, BackendMask::CPU)?;
            Backend::Cpu
        }
    };
    events.progress();
    let model = Model::load_with(
        &request.model_path,
        &ModelOptions {
            backend,
            ..ModelOptions::default()
        },
    )?;
    events.progress();
    let vad = request.vad_path.as_deref().and_then(|path| {
        let vad = load_vad(path);
        vad.inspect_err(|e| eprintln!("codeg-speech: voice activity: {e}; going on without"))
            .ok()
    });

    let mut session = model.session_with(&SessionOptions {
        n_threads: request.threads.clamp(1, 64) as i32,
        ..SessionOptions::default()
    })?;
    session.set_cancel_token(token);
    let mut recognizer = Engine {
        languages: model.capabilities()?.languages,
        hotwords: model.supports(Feature::Vocabulary),
        session,
    };
    // Compile what the graphics card needs now and not at the first word; the
    // second time tells how fast it is.
    recognizer.warm_up()?;
    events.progress();
    let started = Instant::now();
    recognizer.warm_up()?;

    Ok(Loaded {
        warm_up: started.elapsed(),
        version: transcribe_cpp::version(),
        backend: model.device()?.kind,
        hotwords: recognizer.hotwords,
        recognizer: Box::new(recognizer),
        vad: vad.map(|vad| Box::new(vad) as Box<dyn Vad>),
    })
}

fn failure(error: Error) -> Failure {
    Failure {
        code: match &error {
            Error::OutOfMemory(_) => SpeechErrorCode::OutOfMemory,
            Error::ModelFileNotFound(_) | Error::ModelLoad(_) | Error::UnsupportedRole(_) => {
                SpeechErrorCode::ModelLoad
            }
            _ => SpeechErrorCode::Failed,
        },
        message: error.to_string(),
    }
}

/// A megabyte that runs a thousand times faster than speech on the CPU.
fn load_vad(path: &str) -> Result<Voice, Error> {
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend: Backend::Cpu,
            ..ModelOptions::default()
        },
    )?;
    let frame = model.vad_info()?.frame_samples;
    if frame != FRAME as i32 {
        return Err(Error::Other(format!("unexpected frames of {frame}")));
    }
    Ok(Voice(
        model.vad_session_with(&VadSessionOptions { n_threads: 1 })?,
    ))
}

struct Voice(VadSession);

impl Vad for Voice {
    fn feed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
        let fed = self.0.stream_feed(pcm);
        fed.map(|result| result.probs).map_err(|e| e.to_string())
    }

    fn reset(&mut self) {
        self.0.stream_reset();
    }
}

struct Engine {
    session: Session,
    languages: Vec<String>,
    hotwords: bool,
}

impl Engine {
    fn warm_up(&mut self) -> Result<(), Error> {
        let silence = [0.0; SAMPLE_RATE / 2];
        match self.session.run(&silence, &RunOptions::default()) {
            // What it makes of silence does not matter.
            Err(Error::OutputTruncated { .. } | Error::OutputRepetition { .. }) => Ok(()),
            ran => ran.map(drop),
        }
    }
}

impl Recognizer for Engine {
    fn run(
        &mut self,
        pcm: &[f32],
        language: Option<&str>,
        hotwords: &[String],
    ) -> Result<Heard, RunError> {
        let mut options = RunOptions {
            language: text::pick_language(language, &self.languages),
            timestamps: TimestampKind::None,
            ..RunOptions::default()
        };
        if self.hotwords {
            options.vocabulary = hotwords.to_vec();
        }
        let mut ran = self.session.run(pcm, &options);
        if matches!(ran, Err(Error::InvalidArgument(_) | Error::Nul(_))) && !hotwords.is_empty() {
            // A word the model reads as one of its own marks (`<|im_end|>`)
            // fails the run: better without the words than without the text.
            options.vocabulary.clear();
            ran = self.session.run(pcm, &options);
        }
        match ran {
            Ok(transcript) => Ok(heard(transcript)),
            Err(Error::Aborted { .. }) => Err(RunError::Stopped),
            Err(Error::InputTooLong(_)) => Err(RunError::TooMuch(Heard::default())),
            Err(
                Error::OutputTruncated { partial, .. } | Error::OutputRepetition { partial, .. },
            ) => Err(RunError::TooMuch(
                partial.map(|partial| heard(*partial)).unwrap_or_default(),
            )),
            Err(e) => Err(RunError::Failed(failure(e))),
        }
    }
}

fn heard(transcript: Transcript) -> Heard {
    Heard {
        text: text::clean(&transcript.text),
        language: transcript.language.filter(|language| !language.is_empty()),
        cut_short: false,
    }
}
