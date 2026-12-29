//! The host against an engine inside the test: the protocol over an
//! in-memory pipe, and time that passes only when everybody waits. The real
//! process is `machine`'s tests and the end-to-end ones.

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use codeg_protocol::speech::BackendChoice::{self, Auto, Cpu};
use codeg_protocol::speech::{EngineKind, SpeechErrorCode, SpeechEvent, SpeechRequest};
use tokio::io::DuplexStream;
use tokio::task::AbortHandle;
use tokio::time::{sleep, Instant};

use super::link::{read_frame, write_frame, Ended, Link, Running};
use super::*;

const MINUTE: Duration = Duration::from_secs(60);

/// What goes wrong in one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Nothing,
    CrashLoading,
    HangLoading,
    RefuseLoading(SpeechErrorCode),
    CrashFinishing,
    /// Ends as if by the user or the system.
    KilledFinishing,
    HangFinishing,
    RefuseFinishing,
    /// Works this many seconds on each recording, with a sign of life every
    /// ten.
    Slow(u64),
}

/// A computer whose processes do as `faults` says.
struct Lab {
    faults: Box<dyn Fn(usize, BackendChoice) -> Fault + Send + Sync>,
    launches: Mutex<Vec<BackendChoice>>,
    notes: Mutex<BTreeMap<String, String>>,
    free_memory: Option<u64>,
    takes_stand_in: bool,
}

impl Lab {
    /// `faults` by the number of the process (from 0) and its backend.
    fn new(faults: impl Fn(usize, BackendChoice) -> Fault + Send + Sync + 'static) -> Self {
        Self {
            faults: Box::new(faults),
            launches: Mutex::default(),
            notes: Mutex::default(),
            free_memory: None,
            takes_stand_in: true,
        }
    }

    /// Goes wrong on the graphics card only.
    fn bad_card(fault: Fault) -> Self {
        Self::new(move |_, backend| match backend {
            Auto => fault,
            Cpu => Fault::Nothing,
        })
    }

    fn launches(&self) -> Vec<BackendChoice> {
        lock(&self.launches).clone()
    }

    fn note(&self, model: &str) -> Option<String> {
        lock(&self.notes).get(model).cloned()
    }
}

#[async_trait]
impl Machine for Lab {
    async fn launch(&self, backend: BackendChoice) -> Result<Link, VoiceError> {
        let number = {
            let mut launches = lock(&self.launches);
            launches.push(backend);
            launches.len() - 1
        };
        let fault = (self.faults)(number, backend);
        // Small, so that a process that does not read stops the writer.
        let (ours, theirs) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(ours);
        let task = tokio::spawn(engine(theirs, fault));
        Ok(Link {
            reader: Box::new(reader),
            writer: Box::new(writer),
            running: Arc::new(Stub {
                task: task.abort_handle(),
                stopped: AtomicBool::new(false),
                killed: fault == Fault::KilledFinishing,
            }),
        })
    }

    fn free_memory(&self) -> Option<u64> {
        self.free_memory
    }

    fn takes_stand_in(&self) -> bool {
        self.takes_stand_in
    }

    async fn noted_cpu_only(&self, model: &str) -> Option<String> {
        self.note(model)
    }

    async fn note_cpu_only(&self, model: &str, version: Option<&str>) {
        let mut notes = lock(&self.notes);
        match version {
            Some(version) => notes.insert(model.into(), version.into()),
            None => notes.remove(model),
        };
    }
}

struct Stub {
    task: AbortHandle,
    stopped: AtomicBool,
    killed: bool,
}

impl Running for Stub {
    fn kill(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.task.abort();
    }

    fn ended(&self) -> Option<Ended> {
        self.task.is_finished().then(|| Ended {
            how: "the test's engine ended".into(),
            killed: self.killed || self.stopped.load(Ordering::Relaxed),
        })
    }

    fn last_words(&self) -> String {
        String::new()
    }
}

struct Open {
    id: String,
    samples: usize,
    live: bool,
    finished: bool,
}

/// Works through its recordings strictly in order, as the real one does.
async fn engine(mut pipe: DuplexStream, fault: Fault) -> io::Result<()> {
    let mut open: Vec<Open> = Vec::new();
    while let Some((request, audio)) = read_frame::<SpeechRequest>(&mut pipe).await? {
        match request {
            SpeechRequest::Load { backend, .. } => {
                match fault {
                    Fault::CrashLoading => return Ok(()),
                    Fault::HangLoading => std::future::pending().await,
                    Fault::RefuseLoading(code) => {
                        let event = SpeechEvent::Error {
                            id: None,
                            code,
                            message: "no".into(),
                        };
                        return write_frame(&mut pipe, &event, &[]).await;
                    }
                    _ => {}
                }
                let backend = match backend {
                    Auto => "metal",
                    Cpu => "cpu",
                };
                let event = SpeechEvent::Ready {
                    engine: EngineKind::Fake,
                    version: "2".into(),
                    backend: backend.into(),
                    load_ms: 1,
                    hotwords: true,
                };
                write_frame(&mut pipe, &event, &[]).await?;
            }
            SpeechRequest::Start { id, live, .. } => open.push(Open {
                id,
                samples: 0,
                live,
                finished: false,
            }),
            SpeechRequest::Audio { id } => {
                let Some(take) = open.iter_mut().find(|take| take.id == id) else {
                    continue;
                };
                take.samples += audio.len();
                if take.live {
                    let event = SpeechEvent::Partial {
                        id,
                        stable: String::new(),
                        tail: take.samples.to_string(),
                    };
                    write_frame(&mut pipe, &event, &[]).await?;
                }
            }
            SpeechRequest::Finish { id } => {
                for take in open.iter_mut().filter(|take| take.id == id) {
                    take.finished = true;
                }
            }
            SpeechRequest::Cancel { id } => open.retain(|take| take.id != id),
        }
        while open.first().is_some_and(|take| take.finished) {
            let id = open.remove(0);
            let (id, samples) = (id.id, id.samples);
            match fault {
                Fault::CrashFinishing | Fault::KilledFinishing => return Ok(()),
                Fault::HangFinishing => std::future::pending().await,
                Fault::RefuseFinishing => {
                    let event = SpeechEvent::Error {
                        id: Some(id),
                        code: SpeechErrorCode::Failed,
                        message: "no".into(),
                    };
                    write_frame(&mut pipe, &event, &[]).await?;
                    continue;
                }
                Fault::Slow(seconds) if samples > 0 => {
                    for _ in 0..seconds / 10 {
                        sleep(Duration::from_secs(10)).await;
                        let event = SpeechEvent::Progress {
                            id: Some(id.clone()),
                        };
                        write_frame(&mut pipe, &event, &[]).await?;
                    }
                }
                _ => {}
            }
            let event = SpeechEvent::Final {
                id,
                text: samples.to_string(),
                language: None,
                cut_short: false,
            };
            write_frame(&mut pipe, &event, &[]).await?;
        }
    }
    Ok(())
}

fn host(lab: Lab) -> (EngineHost, Arc<Lab>) {
    let lab = Arc::new(lab);
    (EngineHost::on(Arc::default(), lab.clone()), lab)
}

fn spec(model: &str) -> LoadSpec {
    LoadSpec {
        model_id: model.into(),
        model_path: "/nowhere/model.gguf".into(),
        vad_path: None,
        gpu: true,
        idle: Some(15 * MINUTE),
    }
}

/// A recording of `samples`, not finished.
fn record(host: &EngineHost, spec: &LoadSpec, samples: usize) -> Utterance {
    let utterance = UtteranceSpec {
        language: Some("en".into()),
        live: true,
        ..Default::default()
    };
    let take = host.start(spec, utterance);
    for chunk in vec![1i16; samples].chunks(16_000) {
        take.push(chunk);
    }
    take
}

fn code<T: std::fmt::Debug>(result: Result<T, VoiceError>) -> VoiceErrorCode {
    result.unwrap_err().code
}

#[tokio::test(start_paused = true)]
async fn a_recording_is_heard_while_it_is_made_and_at_its_end() {
    let (host, lab) = host(Lab::new(|_, _| Fault::Nothing));
    assert_eq!(host.loaded(), None);
    let take = record(&host, &spec("m"), 40_000);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(take.partial().unwrap().tail, "40000");
    assert_eq!(host.loaded().unwrap().backend, "metal");
    take.push(&[0; 5]);
    let heard = take.finish().await.unwrap();
    assert_eq!(heard.text, "40005");
    assert_eq!(heard.language.as_deref(), Some("en"), "what it was told");
    assert_eq!(take.finish().await.unwrap(), heard, "asked again");

    assert_eq!(
        host.prepare(&spec("m")).await.unwrap(),
        host.loaded().unwrap()
    );
    assert_eq!(lab.launches(), [Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_finished_recording_passes_one_still_being_made() {
    let (host, lab) = host(Lab::new(|_, _| Fault::Slow(40)));
    let still_recording = record(&host, &spec("m"), 100);
    let behind = record(&host, &spec("m"), 200);
    let last = record(&host, &spec("m"), 300);
    let began = Instant::now();
    assert_eq!(behind.finish().await.unwrap().text, "200");
    assert_eq!(began.elapsed().as_secs(), 40);
    // Waiting for more audio is not being stuck.
    sleep(5 * MINUTE).await;
    still_recording.push(&[0; 1]);
    assert_eq!(still_recording.finish().await.unwrap().text, "101");
    assert_eq!(last.finish().await.unwrap().text, "300");
    assert_eq!(lab.launches(), [Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_crashes_is_replaced_by_the_cpu_for_good() {
    for fault in [
        Fault::CrashLoading,
        Fault::CrashFinishing,
        Fault::RefuseLoading(SpeechErrorCode::ModelLoad),
    ] {
        let (first_run, lab) = host(Lab::bad_card(fault));
        let take = record(&first_run, &spec("m"), 20_000);
        let behind = record(&first_run, &spec("m"), 300);
        assert_eq!(take.finish().await.unwrap().text, "20000", "{fault:?}");
        assert_eq!(behind.finish().await.unwrap().text, "300");
        assert_eq!(lab.launches(), [Auto, Cpu]);
        assert_eq!(lab.note("m").as_deref(), Some("2"));

        first_run.release("m").await.unwrap();
        first_run.prepare(&spec("m")).await.unwrap();
        let next_run = EngineHost::on(Arc::default(), lab.clone());
        next_run.prepare(&spec("m")).await.unwrap();
        assert_eq!(lab.launches(), [Auto, Cpu, Cpu, Cpu]);
        // Another model gets its own chance.
        next_run.prepare(&spec("other")).await.unwrap();
        assert_eq!(lab.launches()[4], Auto);
    }
}

#[tokio::test(start_paused = true)]
async fn what_may_be_chance_keeps_a_model_on_the_cpu_for_this_run_only() {
    for (fault, seconds) in [
        (Fault::HangLoading, 25),
        (Fault::HangFinishing, 25),
        (Fault::KilledFinishing, 0),
        (Fault::RefuseFinishing, 0),
        (Fault::RefuseLoading(SpeechErrorCode::OutOfMemory), 0),
    ] {
        let (first_run, lab) = host(Lab::bad_card(fault));
        let began = Instant::now();
        let take = record(&first_run, &spec("m"), 20_000);
        assert_eq!(take.finish().await.unwrap().text, "20000", "{fault:?}");
        assert_eq!(began.elapsed().as_secs(), seconds, "{fault:?}");
        first_run.release("m").await.unwrap();
        first_run.prepare(&spec("m")).await.unwrap();
        assert_eq!(lab.launches(), [Auto, Cpu, Cpu]);
        assert_eq!(lab.note("m"), None);

        let next_run = EngineHost::on(Arc::default(), lab.clone());
        let _ = next_run.prepare(&spec("m")).await;
        assert_eq!(lab.launches()[3], Auto);
    }
}

#[tokio::test(start_paused = true)]
async fn a_broken_model_does_not_switch_the_card_off() {
    let refuse = Fault::RefuseLoading(SpeechErrorCode::ModelLoad);
    let (host, lab) = host(Lab::new(move |number, _| match number {
        0 | 1 => refuse,
        _ => Fault::Nothing,
    }));
    let take = record(&host, &spec("m"), 100);
    assert_eq!(code(take.finish().await), VoiceErrorCode::EngineFailed);
    assert_eq!(lab.note("m"), None);
    host.prepare(&spec("m")).await.unwrap();
    assert_eq!(lab.launches(), [Auto, Cpu, Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_note_of_an_older_engine_is_dropped() {
    let (host, lab) = host(Lab::new(|_, _| Fault::Nothing));
    lock(&lab.notes).insert("m".into(), "1".into());
    host.prepare(&spec("m")).await.unwrap();
    assert_eq!(lab.note("m"), None);
    host.release("m").await.unwrap();
    host.prepare(&spec("m")).await.unwrap();
    assert_eq!(lab.launches(), [Cpu, Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_crash_on_the_cpu_gets_one_more_try() {
    let cpu = LoadSpec {
        gpu: false,
        ..spec("m")
    };
    let (once, lab) = host(Lab::new(|number, _| match number {
        0 => Fault::CrashFinishing,
        _ => Fault::Nothing,
    }));
    let take = record(&once, &cpu, 100);
    assert_eq!(take.finish().await.unwrap().text, "100");
    assert_eq!(lab.launches(), [Cpu, Cpu]);

    // Those behind the one it dies on are not lost with it.
    let (twice, lab) = host(Lab::new(|number, _| match number {
        0 | 1 => Fault::CrashFinishing,
        _ => Fault::Nothing,
    }));
    let bad = record(&twice, &cpu, 100);
    let good = record(&twice, &cpu, 200);
    let (bad, good) = tokio::join!(bad.finish(), good.finish());
    assert_eq!(code(bad), VoiceErrorCode::EngineFailed);
    assert_eq!(good.unwrap().text, "200");
    assert_eq!(lab.launches(), [Cpu, Cpu, Cpu]);
}

#[tokio::test(start_paused = true)]
async fn the_cards_crash_does_not_count_for_the_cpu() {
    let (host, lab) = host(Lab::new(|number, _| match number {
        0 | 1 => Fault::CrashFinishing,
        _ => Fault::Nothing,
    }));
    let take = record(&host, &spec("m"), 100);
    assert_eq!(take.finish().await.unwrap().text, "100");
    assert_eq!(lab.launches(), [Auto, Cpu, Cpu]);
}

#[tokio::test(start_paused = true)]
async fn stuck_on_the_cpu_too_is_a_timeout() {
    for fault in [Fault::HangLoading, Fault::HangFinishing] {
        let (host, lab) = host(Lab::new(move |_, _| fault));
        let began = Instant::now();
        let take = record(&host, &spec("m"), 100);
        assert_eq!(code(take.finish().await), VoiceErrorCode::TimedOut);
        assert_eq!(began.elapsed().as_secs(), 50);
        assert_eq!(lab.launches(), [Auto, Cpu]);
        assert_eq!(host.loaded(), None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_recognition_stops_or_is_stopped() {
    // The engine lets go of it: it stays.
    let (host_, lab) = host(Lab::new(|_, _| Fault::Nothing));
    let take = record(&host_, &spec("m"), 100);
    sleep(Duration::from_secs(1)).await;
    take.cancel();
    assert_eq!(code(take.finish().await), VoiceErrorCode::Cancelled);
    sleep(MINUTE).await;
    assert!(host_.loaded().is_some());
    drop(record(&host_, &spec("m"), 100));
    sleep(MINUTE).await;
    let take = record(&host_, &spec("m"), 100);
    assert_eq!(take.finish().await.unwrap().text, "100");
    assert_eq!(lab.launches(), [Auto]);

    // It does not: it is ended, which is no failure of the card's, and who
    // comes next does not wait for it.
    let (host_, lab) = host(Lab::new(|number, _| match number {
        0 => Fault::HangFinishing,
        _ => Fault::Nothing,
    }));
    let take = record(&host_, &spec("m"), 100);
    tokio::select! {
        _ = take.finish() => panic!("it hangs"),
        _ = sleep(Duration::from_secs(5)) => take.cancel(),
    }
    let began = Instant::now();
    let next = record(&host_, &spec("m"), 200);
    assert_eq!(next.finish().await.unwrap().text, "200");
    assert_eq!(began.elapsed().as_secs(), 1);
    assert_eq!(lab.launches(), [Auto, Auto]);

    // Nor is it held against one that waited already.
    let (host_, lab) = host(Lab::new(|number, _| match number {
        0 => Fault::HangFinishing,
        _ => Fault::Nothing,
    }));
    let take = record(&host_, &spec("m"), 100);
    let next = record(&host_, &spec("m"), 200);
    let began = Instant::now();
    let (_, heard, ()) = tokio::join!(take.finish(), next.finish(), async {
        sleep(Duration::from_secs(5)).await;
        take.cancel();
    });
    assert_eq!(heard.unwrap().text, "200");
    assert_eq!(began.elapsed().as_secs(), 6);
    assert_eq!(lab.launches(), [Auto, Auto]);
}

#[tokio::test(start_paused = true)]
async fn another_model_waits_for_the_one_at_work() {
    let (host, lab) = host(Lab::new(|_, _| Fault::Slow(10)));
    let a = record(&host, &spec("a"), 100);
    let b = record(&host, &spec("b"), 200);
    let cpu = LoadSpec {
        gpu: false,
        ..spec("b")
    };
    let c = record(&host, &cpu, 300);
    let (a, b, c) = tokio::join!(a.finish(), b.finish(), c.finish());
    assert_eq!(a.unwrap().text, "100");
    assert_eq!(b.unwrap().text, "200");
    assert_eq!(c.unwrap().text, "300");
    assert_eq!(lab.launches(), [Auto, Auto, Cpu]);
    let loaded = host.loaded().unwrap();
    assert_eq!((&*loaded.model_id, &*loaded.backend), ("b", "cpu"));
}

#[tokio::test(start_paused = true)]
async fn an_idle_process_is_let_go() {
    let (host, lab) = host(Lab::new(|_, _| Fault::Nothing));
    let take = record(&host, &spec("m"), 100);
    sleep(20 * MINUTE).await;
    assert!(host.loaded().is_some(), "a long recording is not idle");
    take.finish().await.unwrap();
    sleep(14 * MINUTE).await;
    assert!(host.loaded().is_some());
    sleep(2 * MINUTE).await;
    assert_eq!(host.loaded(), None);

    let kept = LoadSpec {
        idle: None,
        ..spec("m")
    };
    host.prepare(&kept).await.unwrap();
    sleep(100 * MINUTE).await;
    assert!(host.loaded().is_some());
    assert_eq!(lab.launches(), [Auto, Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_model_is_released_only_when_nobody_uses_it() {
    let (host, _) = host(Lab::new(|_, _| Fault::Nothing));
    host.release("m").await.unwrap();
    let take = record(&host, &spec("m"), 100);
    assert_eq!(code(host.release("m").await), VoiceErrorCode::ModelInUse);
    host.release("other").await.unwrap();
    take.finish().await.unwrap();
    host.release("other").await.unwrap();
    assert!(host.loaded().is_some());
    host.release("m").await.unwrap();
    assert_eq!(host.loaded(), None);
}

#[tokio::test(start_paused = true)]
async fn nothing_starts_after_the_end() {
    let (host, lab) = host(Lab::new(|_, _| Fault::HangFinishing));
    let take = record(&host, &spec("m"), 100);
    sleep(Duration::from_secs(1)).await;
    host.shut_down();
    assert_eq!(host.loaded(), None);
    assert_eq!(code(take.finish().await), VoiceErrorCode::EngineFailed);
    let error = host.prepare(&spec("m")).await;
    assert_eq!(code(error), VoiceErrorCode::EngineFailed);
    assert_eq!(lab.launches(), [Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_release_build_refuses_the_stand_in() {
    let mut lab = Lab::new(|_, _| Fault::Nothing);
    lab.takes_stand_in = false;
    let (host, lab) = host(lab);
    let take = record(&host, &spec("m"), 100);
    assert_eq!(code(take.finish().await), VoiceErrorCode::EngineMissing);
    assert_eq!(host.loaded(), None);
    assert_eq!(lab.launches(), [Auto]);
}

#[tokio::test(start_paused = true)]
async fn a_model_larger_than_free_memory_is_not_loaded() {
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(3000).unwrap();
    let spec = LoadSpec {
        model_path: file.path().into(),
        ..spec("m")
    };
    for (free, launches) in [(4999, 0), (5000, 1)] {
        let mut lab = Lab::new(|_, _| Fault::Nothing);
        lab.free_memory = Some(free);
        let (host, lab) = host(lab);
        let loaded = host.prepare(&spec).await;
        assert_eq!(loaded.is_ok(), launches == 1);
        if let Err(error) = loaded {
            assert_eq!(error.code, VoiceErrorCode::OutOfMemory);
        }
        assert_eq!(lab.launches().len(), launches);
    }
}

#[tokio::test(start_paused = true)]
async fn what_was_settled_stays_when_another_process_starts_over() {
    let take = Take {
        id: "u".into(),
        audio: Mutex::default(),
        partial: Mutex::default(),
        outcome: watch::Sender::new(None),
    };
    take.hear("One two.".into(), "thr".into());
    take.hear(String::new(), "One".into());
    let partial = lock(&take.partial).clone().unwrap();
    assert_eq!((&*partial.stable, &*partial.tail), ("One two.", "thr"));
    take.hear("One two. Three.".into(), String::new());
    let partial = lock(&take.partial).clone().unwrap();
    assert_eq!(partial.stable, "One two. Three.");
}

#[tokio::test(start_paused = true)]
async fn a_recording_has_an_upper_limit() {
    let (host, _) = host(Lab::new(|_, _| Fault::Nothing));
    let take = host.start(&spec("m"), UtteranceSpec::default());
    take.push(&vec![0; MAX_RECORDING_SAMPLES]);
    take.push(&[0; 100]);
    let heard = take.finish().await.unwrap();
    assert_eq!(heard.text, MAX_RECORDING_SAMPLES.to_string());
    assert!(lock(&take.take.audio).is_empty());
}
