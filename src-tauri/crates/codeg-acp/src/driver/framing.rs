//! LF-only JSONL framing over a child's stdio (task A1; DESIGN §3.1–§3.3).
//!
//! Codex's app-server, Pi's RPC mode and Claude's stream-json all speak one
//! JSON value per line. [`JsonlReader`] reads that:
//!
//! * lines end at LF (`\n`) and nowhere else — not at a lone CR, not at
//!   U+2028 / U+2029 (which Node's `readline` splits on, and which Pi's RPC
//!   docs warn may appear raw inside a JSON string). A CR right before the LF
//!   is dropped, so `\r\n` reads the same;
//! * blank lines are skipped;
//! * a line longer than [`MAX_LINE_BYTES`] (8 MiB) is never buffered whole:
//!   it is reported as [`FrameError::LineTooLong`], which names the limit
//!   and keeps the line's first 4 KiB (enough for a caller to tell whose
//!   line it was, e.g. by a JSON-RPC `id`), and reading resumes after its LF;
//! * a line that does not decode is reported as [`FrameError::InvalidJson`]
//!   for that line alone, and reading goes on;
//! * an I/O error ends the stream.
//!
//! [`JsonlWriter`] writes the other way: the value serialized compactly
//! (which never contains a raw LF), then `\n`, then a flush.

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// The longest line [`JsonlReader::new`] accepts, LF excluded: 8 MiB, the
/// line buffer Codex's app-server works with (DESIGN §3.1).
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// How much of an undecodable line [`FrameError::InvalidJson`] keeps.
const INVALID_LINE_TEXT_BYTES: usize = 4 * 1024;

/// How much of an over-long line [`FrameError::LineTooLong`] keeps.
pub const OVERSIZED_PREFIX_BYTES: usize = 4 * 1024;

/// The capacity the line buffer is trimmed back to after a long line, so a
/// reader does not hold on to megabytes after one big frame.
const KEPT_LINE_CAPACITY: usize = 64 * 1024;

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// A line was over the limit. It was skipped up to its LF; the stream
    /// carries on with the next line.
    #[error("JSONL line {line} is {len} bytes, over the {limit}-byte line limit; it was skipped")]
    LineTooLong {
        /// 1-based number of the line in the stream.
        line: u64,
        /// Its length, LF excluded.
        len: usize,
        limit: usize,
        /// The line's first [`OVERSIZED_PREFIX_BYTES`], lossily decoded, so
        /// the caller can attribute it (a JSON-RPC `id`, a `method`). It
        /// carries whatever the peer wrote: don't log it.
        prefix: String,
    },
    /// A line was read whole but is not JSON, or not the shape asked for.
    /// Only that line is lost; the stream carries on.
    ///
    /// For a typed target, serde's message can quote a value from the line:
    /// summarize it (`acp::stderr_tail::summarize_parser_error`) before it
    /// goes anywhere a user sees.
    #[error("JSONL line {line} could not be decoded: {source}")]
    InvalidJson {
        /// 1-based number of the line in the stream.
        line: u64,
        /// The line's first 4 KiB, lossily decoded, for diagnostics.
        text: String,
        #[source]
        source: serde_json::Error,
    },
    /// A value could not be serialized; nothing was written.
    #[error("could not encode a JSONL frame: {0}")]
    Encode(#[source] serde_json::Error),
    /// Reading or writing the stream failed. On the reading side this ends
    /// the stream: the next [`JsonlReader::next`] returns `None`.
    #[error("JSONL stream I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

impl FrameError {
    /// Whether the stream is still good after this error: a skipped line
    /// costs that line only.
    pub fn is_recoverable(&self) -> bool {
        matches!(self, Self::LineTooLong { .. } | Self::InvalidJson { .. })
    }
}

/// What [`JsonlReader::read_raw`] found.
enum RawLine {
    /// A whole line is in the reader's buffer (LF excluded).
    Line,
    /// A line over the limit went by; this many bytes, LF excluded. Its
    /// first [`OVERSIZED_PREFIX_BYTES`] are in the reader's buffer.
    TooLong(usize),
}

/// Reads one JSON value per LF-terminated line (see the module docs).
pub struct JsonlReader<R> {
    inner: BufReader<R>,
    max_line: usize,
    /// The line being read, up to the limit; for a line over the limit,
    /// its first [`OVERSIZED_PREFIX_BYTES`].
    line: Vec<u8>,
    /// Bytes of the current line seen so far, including any not kept.
    pending: usize,
    /// The current line is over the limit and being skipped.
    overflow: bool,
    /// Lines completed so far.
    line_number: u64,
    /// The stream has ended (EOF or an I/O error).
    done: bool,
}

impl<R> std::fmt::Debug for JsonlReader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonlReader")
            .field("max_line", &self.max_line)
            .field("line_number", &self.line_number)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

impl<R: AsyncRead + Unpin> JsonlReader<R> {
    /// A reader with the [`MAX_LINE_BYTES`] limit.
    pub fn new(reader: R) -> Self {
        Self::with_max_line(reader, MAX_LINE_BYTES)
    }

    /// A reader whose lines may be at most `max_line` bytes, LF excluded.
    pub fn with_max_line(reader: R, max_line: usize) -> Self {
        Self {
            inner: BufReader::with_capacity(KEPT_LINE_CAPACITY, reader),
            max_line,
            line: Vec::new(),
            pending: 0,
            overflow: false,
            line_number: 0,
            done: false,
        }
    }

    /// The next line's value: `None` once the stream has ended, an error for
    /// a line that could not be read (check [`FrameError::is_recoverable`]
    /// before reading on).
    ///
    /// `T` can be `serde_json::Value`, a driver's own message type, or
    /// `Box<serde_json::value::RawValue>` for the line's text as the peer
    /// wrote it.
    ///
    /// Cancel-safe: a `next` dropped mid-line loses nothing, and the next
    /// call carries on where it stopped.
    pub async fn next<T: DeserializeOwned>(&mut self) -> Option<Result<T, FrameError>> {
        if self.done {
            return None;
        }
        loop {
            match self.read_raw().await {
                Err(error) => {
                    self.done = true;
                    return Some(Err(FrameError::Io(error)));
                }
                Ok(None) => {
                    self.done = true;
                    return None;
                }
                Ok(Some(RawLine::TooLong(len))) => {
                    tracing::warn!(
                        target: "codeg_lib::driver::framing",
                        "[framing] skipped JSONL line {} of {len} bytes (limit {} bytes)",
                        self.line_number,
                        self.max_line
                    );
                    let prefix = String::from_utf8_lossy(&self.line).into_owned();
                    self.line.clear();
                    self.line.shrink_to(KEPT_LINE_CAPACITY);
                    return Some(Err(FrameError::LineTooLong {
                        line: self.line_number,
                        len,
                        limit: self.max_line,
                        prefix,
                    }));
                }
                Ok(Some(RawLine::Line)) => {
                    let decoded = decode_line(&self.line, self.line_number);
                    self.line.clear();
                    self.line.shrink_to(KEPT_LINE_CAPACITY);
                    if let Some(decoded) = decoded {
                        return Some(decoded);
                    }
                    // A blank line: nothing to hand out.
                }
            }
        }
    }

    /// Reads up to the next LF, or to EOF for an unterminated last line.
    /// `Ok(None)` at a clean EOF. The line's bytes are in `self.line` unless
    /// it ran over the limit.
    ///
    /// Everything read so far lives in `self`, never in this future, which
    /// is what makes [`Self::next`] cancel-safe.
    async fn read_raw(&mut self) -> std::io::Result<Option<RawLine>> {
        loop {
            let available = self.inner.fill_buf().await?;
            if available.is_empty() {
                if self.pending == 0 {
                    return Ok(None);
                }
                // An unterminated last line.
                break;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let chunk = &available[..newline.unwrap_or(available.len())];
            self.pending = self.pending.saturating_add(chunk.len());
            if !self.overflow {
                if self.pending > self.max_line {
                    // Keep the head only.
                    self.overflow = true;
                    let room = OVERSIZED_PREFIX_BYTES.saturating_sub(self.line.len());
                    self.line.extend_from_slice(&chunk[..room.min(chunk.len())]);
                    self.line.truncate(OVERSIZED_PREFIX_BYTES);
                    self.line.shrink_to(KEPT_LINE_CAPACITY);
                } else {
                    self.line.extend_from_slice(chunk);
                }
            }
            let used = newline.map_or(available.len(), |at| at + 1);
            self.inner.consume(used);
            if newline.is_some() {
                break;
            }
        }
        self.line_number += 1;
        let len = std::mem::take(&mut self.pending);
        if std::mem::take(&mut self.overflow) {
            Ok(Some(RawLine::TooLong(len)))
        } else {
            Ok(Some(RawLine::Line))
        }
    }
}

/// `line` decoded, or `None` for a blank line. A CR before the LF goes.
fn decode_line<T: DeserializeOwned>(line: &[u8], number: u64) -> Option<Result<T, FrameError>> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.iter().all(|&byte| matches!(byte, b' ' | b'\t' | b'\r')) {
        return None;
    }
    Some(
        serde_json::from_slice(line).map_err(|source| FrameError::InvalidJson {
            line: number,
            text: String::from_utf8_lossy(&line[..line.len().min(INVALID_LINE_TEXT_BYTES)])
                .into_owned(),
            source,
        }),
    )
}

/// Writes one JSON value per line (see the module docs).
///
/// Not cancel-safe: a write dropped half-way leaves a torn line behind, so
/// drive each writer from one task.
#[derive(Debug)]
pub struct JsonlWriter<W> {
    inner: W,
}

impl<W: AsyncWrite + Unpin> JsonlWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner }
    }

    /// Serializes `value` compactly and writes it as one line, flushed.
    pub async fn send<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), FrameError> {
        let mut frame = serde_json::to_vec(value).map_err(FrameError::Encode)?;
        frame.push(b'\n');
        self.write_frame(&frame).await?;
        Ok(())
    }

    /// Writes `line`, already serialized, as one line, flushed. A line with
    /// a LF in it would reach the peer as two frames, so it is refused
    /// (`InvalidInput`) and nothing is written.
    pub async fn send_line(&mut self, line: String) -> std::io::Result<()> {
        if line.contains('\n') {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a JSONL frame cannot contain a line feed",
            ));
        }
        let mut frame = line.into_bytes();
        frame.push(b'\n');
        self.write_frame(&frame).await
    }

    /// The stream underneath, e.g. to drop a child's stdin and so close it.
    pub fn into_inner(self) -> W {
        self.inner
    }

    async fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(frame).await?;
        self.inner.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures::FutureExt;
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, ReadBuf};

    /// Hands out its chunks one read at a time, the way a pipe delivers
    /// whatever the writer has flushed so far.
    struct Chunks(VecDeque<Vec<u8>>);

    impl Chunks {
        fn new(chunks: &[&str]) -> Self {
            Self(chunks.iter().map(|chunk| chunk.as_bytes().to_vec()).collect())
        }
    }

    impl AsyncRead for Chunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if let Some(mut chunk) = self.0.pop_front() {
                let n = chunk.len().min(buf.remaining());
                let rest = chunk.split_off(n);
                buf.put_slice(&chunk);
                if !rest.is_empty() {
                    self.0.push_front(rest);
                }
            }
            Poll::Ready(Ok(()))
        }
    }

    /// A pipe that breaks on the first read.
    struct Broken;

    impl AsyncRead for Broken {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::other("pipe broke")))
        }
    }

    async fn all_values<R: AsyncRead + Unpin>(
        reader: &mut JsonlReader<R>,
    ) -> Vec<Result<Value, FrameError>> {
        let mut out = Vec::new();
        while let Some(frame) = reader.next::<Value>().await {
            out.push(frame);
        }
        out
    }

    #[tokio::test]
    async fn a_line_split_across_reads_is_one_frame() {
        let mut reader = JsonlReader::new(Chunks::new(&[
            r#"{"a":"#,
            r#"1}"#,
            "\n{\"b\"",
            ":2}\n",
            "{\"c\":3}\n",
        ]));
        let values: Vec<Value> = all_values(&mut reader)
            .await
            .into_iter()
            .map(|frame| frame.expect("valid frame"))
            .collect();
        assert_eq!(values, [json!({"a": 1}), json!({"b": 2}), json!({"c": 3})]);
        // Ended for good.
        assert!(reader.next::<Value>().await.is_none());
    }

    #[tokio::test]
    async fn crlf_line_endings_and_blank_lines_read_like_lf() {
        let mut reader = JsonlReader::new(Chunks::new(&[
            "{\"a\":1}\r\n\r\n",
            "\n  \n{\"b\":2}\r",
            "\n",
        ]));
        let values: Vec<Value> = all_values(&mut reader)
            .await
            .into_iter()
            .map(|frame| frame.expect("valid frame"))
            .collect();
        assert_eq!(values, [json!({"a": 1}), json!({"b": 2})]);
    }

    /// LF is the only separator: a raw U+2028 inside a string (legal JSON,
    /// and a line break to Node's `readline`) stays inside its frame.
    #[tokio::test]
    async fn only_lf_ends_a_line() {
        let mut reader = JsonlReader::new(Chunks::new(&["{\"s\":\"a\u{2028}b\u{2029}c\"}\n"]));
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"s": "a\u{2028}b\u{2029}c"}));
        assert!(reader.next::<Value>().await.is_none());
    }

    /// An oversized line is an error that names the limit, and the reader
    /// picks up again at the next line — however the long one was chunked.
    #[tokio::test]
    async fn an_oversized_line_is_reported_and_skipped() {
        let long = format!("{{\"a\":\"{}\"}}", "x".repeat(40));
        let (head, tail) = long.split_at(10);
        let mut reader = JsonlReader::with_max_line(
            Chunks::new(&["{\"ok\":1}\n", head, tail, "\n{\"ok\":", "2}\n"]),
            32,
        );
        let frames = all_values(&mut reader).await;
        assert_eq!(frames.len(), 3, "{frames:?}");
        assert_eq!(frames[0].as_ref().expect("first"), &json!({"ok": 1}));
        let error = frames[1].as_ref().expect_err("the long line");
        match error {
            FrameError::LineTooLong {
                line,
                len,
                limit,
                prefix,
            } => {
                assert_eq!((*line, *len, *limit), (2, long.len(), 32));
                // Shorter than the prefix limit: kept whole.
                assert_eq!(prefix, &long);
            }
            other => panic!("expected LineTooLong, got {other:?}"),
        }
        assert!(error.is_recoverable());
        assert!(error.to_string().contains("32-byte"), "{error}");
        assert_eq!(frames[2].as_ref().expect("resynced"), &json!({"ok": 2}));
    }

    /// Of a line far over the limit only the first 4 KiB are kept, however
    /// it was chunked, and the next line reads normally.
    #[tokio::test]
    async fn an_oversized_line_keeps_a_bounded_prefix() {
        let pad = "z".repeat(3 * OVERSIZED_PREFIX_BYTES);
        let long = format!("{{\"id\":7,\"result\":\"{pad}\"}}");
        let (head, tail) = long.split_at(100);
        let mut reader = JsonlReader::with_max_line(
            Chunks::new(&[head, tail, "\n{\"ok\":1}\n"]),
            1024,
        );
        match reader.next::<Value>().await {
            Some(Err(FrameError::LineTooLong { len, prefix, .. })) => {
                assert_eq!(len, long.len());
                assert_eq!(prefix, long[..OVERSIZED_PREFIX_BYTES]);
            }
            other => panic!("expected LineTooLong, got {other:?}"),
        }
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"ok": 1}));
    }

    #[tokio::test]
    async fn a_line_exactly_at_the_limit_is_accepted() {
        let line = r#"{"a":"0123456"}"#;
        let mut reader = JsonlReader::with_max_line(Chunks::new(&[line, "\n"]), line.len());
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"a": "0123456"}));
    }

    /// An oversized last line with no LF still reports, then the stream ends.
    #[tokio::test]
    async fn an_oversized_unterminated_last_line_is_reported() {
        let mut reader = JsonlReader::with_max_line(Chunks::new(&["0123456789"]), 4);
        let frames = all_values(&mut reader).await;
        assert!(
            matches!(
                frames.as_slice(),
                [Err(FrameError::LineTooLong { line: 1, len: 10, limit: 4, prefix })]
                    if prefix == "0123456789"
            ),
            "{frames:?}"
        );
    }

    #[tokio::test]
    async fn an_invalid_line_is_an_error_for_that_line_only() {
        let mut reader = JsonlReader::new(Chunks::new(&["not json\n{\"a\":1}\n"]));
        match reader.next::<Value>().await {
            Some(Err(error @ FrameError::InvalidJson { .. })) => {
                assert!(error.is_recoverable());
                let FrameError::InvalidJson { line, text, .. } = &error else {
                    unreachable!()
                };
                assert_eq!(*line, 1);
                assert_eq!(text, "not json");
            }
            other => panic!("expected InvalidJson, got {other:?}"),
        }
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"a": 1}));
        assert!(reader.next::<Value>().await.is_none());
    }

    /// A process killed mid-write leaves a torn last line: reported, and then
    /// the stream ends.
    #[tokio::test]
    async fn a_torn_last_line_is_reported_before_the_end() {
        let mut reader = JsonlReader::new(Chunks::new(&["{\"a\":1}\n{\"b\":"]));
        let frames = all_values(&mut reader).await;
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert_eq!(frames[0].as_ref().expect("first"), &json!({"a": 1}));
        assert!(matches!(
            frames[1],
            Err(FrameError::InvalidJson { line: 2, .. })
        ));
    }

    #[tokio::test]
    async fn a_typed_target_and_raw_text_both_decode() {
        #[derive(Debug, serde::Deserialize)]
        struct Ping {
            id: u32,
        }

        let mut reader = JsonlReader::new(Chunks::new(&["{\"id\":7}\n{\"id\": 8}\r\n"]));
        let ping: Ping = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(ping.id, 7);
        let raw: Box<serde_json::value::RawValue> =
            reader.next().await.expect("a frame").expect("valid");
        // As the peer wrote it, minus the CR.
        assert_eq!(raw.get(), "{\"id\": 8}");
    }

    /// An I/O error ends the stream: reported once, then `None`.
    #[tokio::test]
    async fn an_io_error_ends_the_stream() {
        let mut reader = JsonlReader::new(Chunks::new(&["{\"a\":1}\n"]).chain(Broken));
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"a": 1}));
        match reader.next::<Value>().await {
            Some(Err(error @ FrameError::Io(_))) => assert!(!error.is_recoverable()),
            other => panic!("expected Io, got {other:?}"),
        }
        assert!(reader.next::<Value>().await.is_none());
    }

    /// A `next` dropped while a line is half in (a `select!` losing to a
    /// shutdown, say) keeps what it read.
    #[tokio::test]
    async fn next_is_cancel_safe() {
        let (mut tx, rx) = tokio::io::duplex(1024);
        let mut reader = JsonlReader::new(rx);
        tx.write_all(b"{\"a\":").await.expect("write");
        assert!(
            reader.next::<Value>().now_or_never().is_none(),
            "half a line is not a frame"
        );
        tx.write_all(b"1}\n").await.expect("write");
        let value: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(value, json!({"a": 1}));
    }

    #[tokio::test]
    async fn the_writer_puts_one_value_per_line_and_refuses_a_line_feed() {
        let mut writer = JsonlWriter::new(Vec::new());
        writer.send(&json!({"a": "x\ny"})).await.expect("send");
        writer
            .send_line(r#"{"b":2}"#.to_string())
            .await
            .expect("send line");
        let refused = writer
            .send_line("{\"c\":\n3}".to_string())
            .await
            .expect_err("a raw LF splits the frame");
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
        let written = String::from_utf8(writer.into_inner()).expect("utf-8");
        // The newline inside the string is escaped; each frame ends in LF.
        assert_eq!(written, "{\"a\":\"x\\ny\"}\n{\"b\":2}\n");
    }

    /// What the writer sends, the reader reads back, over a real pipe.
    #[tokio::test]
    async fn writer_and_reader_round_trip() {
        let (client, server) = tokio::io::duplex(64);
        let mut writer = JsonlWriter::new(client);
        let mut reader = JsonlReader::new(server);
        let sent = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping",
            "params": {"t": "\u{2028}"}
        });
        let send = async {
            writer.send(&sent).await.expect("send");
            drop(writer);
        };
        let (_, received) = tokio::join!(send, reader.next::<Value>());
        assert_eq!(received.expect("a frame").expect("valid"), sent);
        assert!(reader.next::<Value>().await.is_none());
    }

    /// Bytes past the reader's buffer are not lost when they straddle reads.
    #[tokio::test]
    async fn a_long_line_within_the_limit_spans_many_buffer_fills() {
        let value = json!({"blob": "y".repeat(3 * KEPT_LINE_CAPACITY)});
        let mut bytes = serde_json::to_vec(&value).expect("serialize");
        bytes.push(b'\n');
        let mut reader = JsonlReader::new(&bytes[..]);
        let read: Value = reader.next().await.expect("a frame").expect("valid");
        assert_eq!(read, value);
        let mut rest = Vec::new();
        reader.inner.read_to_end(&mut rest).await.expect("drained");
        assert!(rest.is_empty());
    }
}
