//! The recordings under way: whether each one's audio is whole and in order,
//! who waits for its text, and when it is forgotten. What recognizes them is
//! behind [`Recognition`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::voice::types::{
    AppendResult, PartialText, Transcript, VoiceError, VoiceErrorCode, MAX_RECORDING_SAMPLES,
};

/// A recording that has heard nothing from its page for this long is
/// forgotten, and so is a result after it was there.
const KEEP: Duration = Duration::from_secs(60);

/// Recordings not yet recognized, over all pages. Each may hold 19 MB.
const MAX_RECORDINGS: usize = 8;

/// One recording on its way to text, on this machine or in the cloud.
#[async_trait]
pub(super) trait Recognition: Send + Sync {
    /// The next samples. Never waits.
    fn push(&self, samples: &[i16]);
    fn partial(&self) -> Option<PartialText>;
    /// There is no more audio. Called once.
    async fn finish(&self) -> Result<Transcript, VoiceError>;
    fn cancel(&self);
}

type Outcome = Result<Transcript, VoiceError>;

enum Phase {
    /// Audio is coming in.
    Open(Arc<dyn Recognition>),
    /// Being recognized; the outcome will be sent.
    Finishing(Arc<dyn Recognition>, watch::Receiver<Option<Outcome>>),
    /// Kept for a page whose connection broke while it waited.
    Done(watch::Receiver<Option<Outcome>>),
}

struct Recording {
    client_id: String,
    /// Samples taken so far.
    received: u64,
    touched: Instant,
    phase: Phase,
    cancel: CancellationToken,
}

impl Recording {
    fn end(self) {
        self.cancel.cancel();
        if let Phase::Open(recognition) | Phase::Finishing(recognition, _) = &self.phase {
            recognition.cancel();
        }
    }
}

#[derive(Default)]
pub(super) struct Recordings {
    by_id: Mutex<HashMap<String, Recording>>,
}

impl Recordings {
    /// Take up a recording, and give up the one the same page left open. One
    /// that is being recognized stays: its page is waiting for the text, also
    /// when the next recording has begun in another composer.
    pub(super) fn open(
        self: &Arc<Self>,
        client_id: String,
        recognition: Arc<dyn Recognition>,
    ) -> Result<String, VoiceError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (last, full) = {
            let mut by_id = self.lock();
            let last = by_id
                .iter()
                .find(|(_, r)| r.client_id == client_id && matches!(r.phase, Phase::Open(_)))
                .map(|(id, _)| id.clone());
            let last = last.and_then(|id| by_id.remove(&id));
            let busy = by_id
                .values()
                .filter(|r| !matches!(r.phase, Phase::Done(_)))
                .count();
            let full = busy >= MAX_RECORDINGS;
            if !full {
                by_id.insert(
                    id.clone(),
                    Recording {
                        client_id,
                        received: 0,
                        touched: Instant::now(),
                        phase: Phase::Open(recognition.clone()),
                        cancel: CancellationToken::new(),
                    },
                );
            }
            (last, full)
        };
        if let Some(last) = last {
            last.end();
        }
        if full {
            recognition.cancel();
            return Err(VoiceError::new(
                VoiceErrorCode::Internal,
                "Too many recordings at once",
            ));
        }
        self.forget_when_idle(id.clone());
        Ok(id)
    }

    /// Take samples that begin at `offset`. What is already here is skipped;
    /// after a gap nothing is taken, and the answer says where to go on.
    pub(super) fn append(
        &self,
        id: &str,
        offset: u64,
        samples: &[i16],
    ) -> Result<AppendResult, VoiceError> {
        // Held while pushing, so that pieces sent twice at once stay in order.
        let mut by_id = self.lock();
        let recording = by_id.get_mut(id).ok_or_else(gone)?;
        recording.touched = Instant::now();
        let Phase::Open(recognition) = &recording.phase else {
            // `finish` has all of it: this is a piece sent again.
            return Ok(AppendResult {
                expected_offset: recording.received,
                partial: None,
            });
        };
        if offset <= recording.received {
            let end = offset.saturating_add(samples.len() as u64);
            if end > MAX_RECORDING_SAMPLES as u64 {
                return Err(VoiceError::new(
                    VoiceErrorCode::AudioTooLong,
                    "The recording is too long",
                ));
            }
            if end > recording.received {
                recognition.push(&samples[(recording.received - offset) as usize..]);
                recording.received = end;
            }
        }
        Ok(AppendResult {
            expected_offset: recording.received,
            partial: recognition.partial(),
        })
    }

    /// The recording's text. The recognition goes on when the caller goes
    /// away, and asking again, for as long as the outcome is kept, gives the
    /// same one: a phone may lose its connection while it waits.
    pub(super) async fn finish(self: &Arc<Self>, id: &str, total_samples: u64) -> Outcome {
        let mut outcome = self.begin_finish(id, total_samples)?;
        let settled = match outcome.wait_for(Option::is_some).await {
            Ok(settled) => settled.clone(),
            Err(_) => None,
        };
        settled.unwrap_or_else(|| {
            Err(VoiceError::new(
                VoiceErrorCode::Internal,
                "The recognition ended without an answer",
            ))
        })
    }

    fn begin_finish(
        self: &Arc<Self>,
        id: &str,
        total_samples: u64,
    ) -> Result<watch::Receiver<Option<Outcome>>, VoiceError> {
        let mut by_id = self.lock();
        let recording = by_id.get_mut(id).ok_or_else(gone)?;
        let recognition = match &recording.phase {
            Phase::Finishing(_, outcome) | Phase::Done(outcome) => return Ok(outcome.clone()),
            Phase::Open(recognition) => recognition.clone(),
        };
        if recording.received < total_samples {
            // The page sends the rest now.
            recording.touched = Instant::now();
            return Err(VoiceError::new(
                VoiceErrorCode::AudioIncomplete,
                format!(
                    "Only {} of {total_samples} samples have arrived",
                    recording.received
                ),
            ));
        }
        let (tell, outcome) = watch::channel(None);
        recording.phase = Phase::Finishing(recognition.clone(), outcome.clone());
        let cancel = recording.cancel.clone();
        drop(by_id);

        let recordings = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(VoiceError::new(
                    VoiceErrorCode::Cancelled,
                    "The recognition was cancelled",
                )),
                outcome = recognition.finish() => outcome,
            };
            if let Err(e) = &outcome {
                if e.code != VoiceErrorCode::Cancelled {
                    tracing::warn!(target: "codeg_lib::voice::session", "[voice] recognition failed ({}): {e}", e.code.as_str());
                }
            }
            tell.send_replace(Some(outcome));
            recordings.settle(&id);
        });
        Ok(outcome)
    }

    /// Lets go of the audio, and keeps the outcome for a while.
    fn settle(&self, id: &str) {
        let mut by_id = self.lock();
        if let Some(recording) = by_id.get_mut(id) {
            if let Phase::Finishing(_, outcome) = &recording.phase {
                recording.phase = Phase::Done(outcome.clone());
                recording.touched = Instant::now();
            }
        }
    }

    /// Forget a recording, stopping what is being done about it.
    pub(super) fn cancel(&self, id: &str) {
        let recording = self.lock().remove(id);
        if let Some(recording) = recording {
            recording.end();
        }
    }

    pub(super) fn cancel_all(&self) {
        let all = std::mem::take(&mut *self.lock());
        for recording in all.into_values() {
            recording.end();
        }
    }

    fn forget_when_idle(self: &Arc<Self>, id: String) {
        let recordings = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut wait = KEEP;
            loop {
                tokio::time::sleep(wait).await;
                let left = recordings.upgrade().and_then(|r| r.forget_if_idle(&id));
                match left {
                    Some(left) => wait = left,
                    None => return,
                }
            }
        });
    }

    /// `None` when the recording is gone, else how long to leave it alone.
    fn forget_if_idle(&self, id: &str) -> Option<Duration> {
        let mut by_id = self.lock();
        let recording = by_id.get(id)?;
        if matches!(recording.phase, Phase::Finishing(..)) {
            // The engine and the cloud have their own time limits.
            return Some(KEEP);
        }
        let left = KEEP.saturating_sub(recording.touched.elapsed());
        if !left.is_zero() {
            return Some(left);
        }
        let recording = by_id.remove(id);
        drop(by_id);
        if let Some(recording) = recording {
            recording.end();
        }
        None
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Recording>> {
        self.by_id.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn gone() -> VoiceError {
    VoiceError::new(VoiceErrorCode::SessionGone, "The recording is not known")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use tokio::sync::Semaphore;

    use super::*;

    /// Answers with how many samples it got, once `answers` lets it.
    struct Fake {
        pushed: Mutex<Vec<i16>>,
        finishes: AtomicUsize,
        cancelled: AtomicBool,
        answers: Semaphore,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                pushed: Mutex::default(),
                finishes: AtomicUsize::new(0),
                cancelled: AtomicBool::new(false),
                answers: Semaphore::new(0),
            })
        }

        fn pushed(&self) -> Vec<i16> {
            self.pushed.lock().unwrap().clone()
        }

        fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }

        async fn asked_to_finish(&self) {
            while self.finishes.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        }
    }

    #[async_trait]
    impl Recognition for Fake {
        fn push(&self, samples: &[i16]) {
            self.pushed.lock().unwrap().extend_from_slice(samples);
        }

        fn partial(&self) -> Option<PartialText> {
            Some(PartialText {
                stable: String::new(),
                tail: self.pushed().len().to_string(),
            })
        }

        async fn finish(&self) -> Result<Transcript, VoiceError> {
            self.finishes.fetch_add(1, Ordering::SeqCst);
            self.answers.acquire().await.unwrap().forget();
            Ok(said(&self.pushed().len().to_string()))
        }

        /// Only noted: that a recognizer which is slow to stop holds nobody
        /// up is part of what is tested.
        fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }

    fn said(text: &str) -> Transcript {
        Transcript {
            text: text.into(),
            language: None,
            cut_short: false,
        }
    }

    fn open(recordings: &Arc<Recordings>, client: &str) -> (String, Arc<Fake>) {
        let fake = Fake::new();
        let id = recordings.open(client.into(), fake.clone()).unwrap();
        (id, fake)
    }

    fn code<T: std::fmt::Debug>(result: Result<T, VoiceError>) -> VoiceErrorCode {
        result.unwrap_err().code
    }

    /// `finish` on a task of its own, as far as the recognizer.
    async fn finishing(
        recordings: &Arc<Recordings>,
        id: &str,
        total: u64,
        fake: &Fake,
    ) -> tokio::task::JoinHandle<Outcome> {
        let (recordings, id) = (recordings.clone(), id.to_string());
        let task = tokio::spawn(async move { recordings.finish(&id, total).await });
        fake.asked_to_finish().await;
        task
    }

    #[tokio::test]
    async fn repeats_are_skipped_and_gaps_are_asked_for() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        let expected = |offset: u64, samples: &[i16]| {
            recordings
                .append(&id, offset, samples)
                .unwrap()
                .expected_offset
        };
        assert_eq!(expected(0, &[1, 2, 3]), 3);
        assert_eq!(expected(0, &[1, 2, 3]), 3);
        assert_eq!(expected(1, &[2, 3, 4]), 4);
        assert_eq!(expected(6, &[7]), 4);
        assert_eq!(expected(4, &[5, 6]), 6);
        assert_eq!(expected(6, &[]), 6);
        assert_eq!(fake.pushed(), [1, 2, 3, 4, 5, 6]);
        let partial = recordings.append(&id, 6, &[]).unwrap().partial.unwrap();
        assert_eq!(partial.tail, "6");
        assert_eq!(
            code(recordings.append("other", 0, &[1])),
            VoiceErrorCode::SessionGone
        );
    }

    #[tokio::test]
    async fn a_recording_has_a_longest_length() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        let all = vec![0; MAX_RECORDING_SAMPLES];
        recordings.append(&id, 0, &all).unwrap();
        let over = recordings.append(&id, all.len() as u64, &[1]);
        assert_eq!(code(over), VoiceErrorCode::AudioTooLong);
        assert_eq!(
            code(recordings.append(&id, 0, &vec![0; all.len() + 1])),
            VoiceErrorCode::AudioTooLong
        );
        // What came before can still be recognized.
        fake.answers.add_permits(1);
        assert!(recordings.finish(&id, all.len() as u64).await.is_ok());
    }

    #[tokio::test]
    async fn finish_wants_all_the_audio() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        recordings.append(&id, 0, &[1, 2]).unwrap();
        assert_eq!(
            code(recordings.finish(&id, 3).await),
            VoiceErrorCode::AudioIncomplete
        );
        recordings.append(&id, 2, &[3]).unwrap();
        fake.answers.add_permits(1);
        assert_eq!(recordings.finish(&id, 3).await, Ok(said("3")));
        assert_eq!(
            code(recordings.finish("other", 0).await),
            VoiceErrorCode::SessionGone
        );
    }

    #[tokio::test]
    async fn a_broken_connection_does_not_lose_the_text() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        recordings.append(&id, 0, &[1, 2]).unwrap();
        let caller = finishing(&recordings, &id, 2, &fake).await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        fake.answers.add_permits(1);
        assert_eq!(recordings.finish(&id, 2).await, Ok(said("2")));
        assert_eq!(recordings.finish(&id, 2).await, Ok(said("2")));
        // A last piece whose answer was lost, sent again.
        let again = recordings.append(&id, 0, &[1, 2]).unwrap();
        assert_eq!(again.expected_offset, 2);
        assert_eq!(fake.finishes.load(Ordering::SeqCst), 1);
        assert_eq!(fake.pushed(), [1, 2]);
        assert!(!fake.cancelled());
    }

    #[tokio::test]
    async fn cancelling_ends_a_recording_in_any_phase() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        recordings.cancel(&id);
        recordings.cancel(&id);
        assert!(fake.cancelled());
        assert_eq!(
            code(recordings.append(&id, 0, &[1])),
            VoiceErrorCode::SessionGone
        );

        let (id, fake) = open(&recordings, "page");
        let caller = finishing(&recordings, &id, 0, &fake).await;
        recordings.cancel(&id);
        assert!(fake.cancelled());
        assert_eq!(code(caller.await.unwrap()), VoiceErrorCode::Cancelled);
        assert_eq!(
            code(recordings.finish(&id, 0).await),
            VoiceErrorCode::SessionGone
        );
    }

    #[tokio::test]
    async fn a_page_has_one_open_recording() {
        let recordings = Arc::new(Recordings::default());
        let (first, first_fake) = open(&recordings, "page");
        let (_, other_fake) = open(&recordings, "other page");
        let (second, second_fake) = open(&recordings, "page");
        assert!(first_fake.cancelled());
        assert!(!other_fake.cancelled());
        assert_eq!(
            code(recordings.append(&first, 0, &[1])),
            VoiceErrorCode::SessionGone
        );

        // The next recording does not take away words already spoken.
        let caller = finishing(&recordings, &second, 0, &second_fake).await;
        open(&recordings, "page");
        assert!(!second_fake.cancelled());
        second_fake.answers.add_permits(1);
        assert_eq!(caller.await.unwrap(), Ok(said("0")));
    }

    #[tokio::test]
    async fn there_is_a_most_at_once() {
        let recordings = Arc::new(Recordings::default());
        let opened: Vec<_> = (0..MAX_RECORDINGS)
            .map(|i| open(&recordings, &format!("page {i}")))
            .collect();
        let refused = Fake::new();
        assert!(recordings.open("one more".into(), refused.clone()).is_err());
        assert!(refused.cancelled());
        // A finished one no longer counts.
        let (id, fake) = &opened[0];
        fake.answers.add_permits(1);
        recordings.finish(id, 0).await.unwrap();
        while recordings.open("one more".into(), Fake::new()).is_err() {
            tokio::task::yield_now().await;
        }

        recordings.cancel_all();
        assert!(opened[1..].iter().all(|(_, fake)| fake.cancelled()));
    }

    #[tokio::test(start_paused = true)]
    async fn an_abandoned_recording_is_forgotten() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        tokio::time::sleep(Duration::from_secs(40)).await;
        recordings.append(&id, 0, &[1]).unwrap();
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert!(!fake.cancelled());
        tokio::time::sleep(Duration::from_secs(21)).await;
        assert!(fake.cancelled());
        assert_eq!(
            code(recordings.append(&id, 1, &[2])),
            VoiceErrorCode::SessionGone
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_recognition_is_waited_for_and_its_text_kept_a_while() {
        let recordings = Arc::new(Recordings::default());
        let (id, fake) = open(&recordings, "page");
        let caller = finishing(&recordings, &id, 0, &fake).await;
        tokio::time::sleep(KEEP * 5).await;
        assert!(!fake.cancelled());
        fake.answers.add_permits(1);
        assert_eq!(caller.await.unwrap(), Ok(said("0")));
        tokio::time::sleep(KEEP / 2).await;
        assert_eq!(recordings.finish(&id, 0).await, Ok(said("0")));
        tokio::time::sleep(KEEP).await;
        assert_eq!(
            code(recordings.finish(&id, 0).await),
            VoiceErrorCode::SessionGone
        );
    }
}
