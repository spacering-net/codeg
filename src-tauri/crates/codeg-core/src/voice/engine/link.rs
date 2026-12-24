//! The pipes to an engine process, whatever is at their other end: the real
//! program, or a stand-in inside the test.

use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use codeg_protocol::speech::{
    decode_head, decode_json, encode_frame, samples_from_bytes, SpeechEvent, SpeechRequest,
    FRAME_HEAD_LEN, SAMPLE_RATE,
};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{lock, Take};

pub(super) struct Link {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    pub running: Arc<dyn Running>,
}

/// The process itself. Dropping it ends it.
pub(super) trait Running: Send + Sync {
    fn kill(&self);
    /// `None` while it runs.
    fn ended(&self) -> Option<Ended>;
    /// The end of what it wrote to stderr.
    fn last_words(&self) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ended {
    /// For the log.
    pub how: String,
    /// Somebody ended it (the user, the system short of memory), so it did
    /// not crash.
    pub killed: bool,
}

pub(super) async fn wait_ended(running: &dyn Running, patience: Duration) -> Option<Ended> {
    let deadline = Instant::now() + patience;
    loop {
        let ended = running.ended();
        if ended.is_some() || Instant::now() >= deadline {
            return ended;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// One frame; `None` when the other end closed between frames.
pub(super) async fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<(T, Vec<i16>)>> {
    let mut head = [0u8; FRAME_HEAD_LEN];
    let mut filled = 0;
    while filled < FRAME_HEAD_LEN {
        match reader.read(&mut head[filled..]).await? {
            0 if filled == 0 => return Ok(None),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => filled += n,
        }
    }
    let (json_len, audio_len) = decode_head(head)?;
    let mut body = vec![0u8; json_len + audio_len];
    reader.read_exact(&mut body).await?;
    let message = decode_json(&body[..json_len])?;
    Ok(Some((message, samples_from_bytes(&body[json_len..]))))
}

/// What a process told, with the number of the process: words of one that has
/// been replaced can still be on their way.
pub(super) struct News {
    pub process: u64,
    pub what: What,
}

pub(super) enum What {
    Event(SpeechEvent),
    Ended(Ended),
}

pub(super) async fn read_events(
    process: u64,
    mut reader: Box<dyn AsyncRead + Send + Unpin>,
    running: Arc<dyn Running>,
    news: mpsc::UnboundedSender<News>,
) {
    let garbage = loop {
        match read_frame::<SpeechEvent>(&mut reader).await {
            Ok(Some((event, _))) => {
                let what = What::Event(event);
                if news.send(News { process, what }).is_err() {
                    return;
                }
            }
            Ok(None) => break None,
            Err(e) => break Some(e),
        }
    };
    // The pipe closes a moment before the exit status is there.
    let ended = wait_ended(&*running, Duration::from_millis(500)).await;
    let ended = ended.unwrap_or_else(|| Ended {
        how: match garbage {
            Some(e) => format!("it cannot be understood: {e}"),
            None => "it closed its output".into(),
        },
        killed: false,
    });
    let what = What::Ended(ended);
    let _ = news.send(News { process, what });
}

pub(super) enum Out {
    Say(SpeechRequest),
    /// A stretch of a recording. Copied only when its turn comes, so that a
    /// process that stopped reading does not pile up audio here.
    Audio(Arc<Take>, Range<usize>),
}

/// Ends when the process does not read any more; that it is gone is noticed
/// on the reading side.
pub(super) async fn write_requests(
    mut writer: Box<dyn AsyncWrite + Send + Unpin>,
    mut requests: mpsc::UnboundedReceiver<Out>,
) {
    while let Some(out) = requests.recv().await {
        let written = match out {
            Out::Say(request) => write_frame(&mut writer, &request, &[]).await,
            Out::Audio(take, range) => write_audio(&mut writer, &take, range).await,
        };
        if written.is_err() {
            return;
        }
    }
}

async fn write_audio(
    writer: &mut (impl AsyncWrite + Unpin),
    take: &Take,
    range: Range<usize>,
) -> io::Result<()> {
    for from in range.clone().step_by(SAMPLE_RATE) {
        let to = range.end.min(from + SAMPLE_RATE);
        // None: the recording is over (cancelled, or failed).
        let Some(samples) = lock(&take.audio).get(from..to).map(<[i16]>::to_vec) else {
            return Ok(());
        };
        let request = SpeechRequest::Audio {
            id: take.id.clone(),
        };
        write_frame(writer, &request, &samples).await?;
    }
    Ok(())
}

pub(super) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &impl serde::Serialize,
    audio: &[i16],
) -> io::Result<()> {
    let frame = encode_frame(message, audio)?;
    writer.write_all(&frame).await?;
    writer.flush().await
}
