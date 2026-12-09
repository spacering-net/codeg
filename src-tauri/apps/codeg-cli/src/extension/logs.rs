//! `codeg-cli extension logs ID [-f]` (extensions plan §9.2): prints the
//! instance's log lines (`route::LOGS`); `-f` long-polls with `after` = the
//! previous `next` and `waitMs` = `cli_wire::MAX_LOG_WAIT_MS` until
//! interrupted, noting a `gap`. Lines are `time level source message`, or
//! one JSON object per line with `--json`. Stream C2.

use std::future::Future;
use std::io::Write;
use std::str::FromStr;

use codeg_extension::cli_wire::{
    ExtensionLogLine, LogSource, LogsRequest, LogsResponse, MAX_LOG_WAIT_MS,
};
use codeg_extension::ids::InstanceId;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::run::Signals;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::LogsArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &LogsArgs, env: &Env) -> Result<i32, Failure> {
    let instance = instance_arg(&args.id)?;
    let client = HostClient::connect(global, env).await?;
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    if !args.follow {
        return show(&client, &instance, args.json, &mut out, &mut err).await;
    }
    let mut signals = Signals::install();
    let code = follow_until(
        &client,
        &instance,
        args.json,
        &mut out,
        &mut err,
        signals.recv(),
    )
    .await?;
    Err(Failure::interrupted(
        code,
        format!("stopped following the log of {instance}"),
    ))
}

/// An `ID` argument: `<publisher>.<name>` or `dev:<publisher>.<name>`.
pub(super) fn instance_arg(raw: &str) -> Result<InstanceId, Failure> {
    InstanceId::from_str(raw).map_err(|error| {
        Failure::usage(
            "invalid_extension_id",
            format!(
                "{error}; an extension is <publisher>.<name>, or dev:<publisher>.<name> for a \
                 development link"
            ),
        )
    })
}

/// The log as it is now.
async fn show(
    client: &HostClient,
    instance: &InstanceId,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, Failure> {
    let request = LogsRequest {
        instance: instance.clone(),
        after: 0,
        wait_ms: 0,
    };
    let answer = client.logs(&request).await?;
    print_batch(&answer, json, out, err);
    Ok(0)
}

/// Prints the log, then every new line as it comes (long polls with the
/// previous answer's cursor), until `interrupt` completes; returns its exit
/// code (130 / 143). Nothing else is sent once it fired: it is checked
/// before each poll.
pub(super) async fn follow_until<F>(
    client: &HostClient,
    instance: &InstanceId,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
    interrupt: F,
) -> Result<i32, Failure>
where
    F: Future<Output = i32>,
{
    tokio::pin!(interrupt);
    let mut after = 0;
    let mut wait_ms = 0;
    loop {
        let request = LogsRequest {
            instance: instance.clone(),
            after,
            wait_ms,
        };
        let answer = tokio::select! {
            biased;
            code = &mut interrupt => return Ok(code),
            answer = client.logs(&request) => answer?,
        };
        print_batch(&answer, json, out, err);
        after = answer.next;
        wait_ms = MAX_LOG_WAIT_MS;
    }
}

/// One answer: a note on `err` when lines were dropped, then the lines on
/// `out` (text, or one JSON object each).
fn print_batch(answer: &LogsResponse, json: bool, out: &mut dyn Write, err: &mut dyn Write) {
    if answer.gap {
        text_line(
            err,
            "codeg-cli: some log lines were dropped before these (Codeg keeps only the newest)",
        );
    }
    for line in &answer.lines {
        if json {
            json_line(out, line);
        } else {
            text_line(out, &log_line_text(line));
        }
    }
}

/// `time level source message`, the time in UTC.
pub(super) fn log_line_text(line: &ExtensionLogLine) -> String {
    let source = match line.source {
        LogSource::Log => "log",
        LogSource::Stderr => "stderr",
        LogSource::Host => "codeg",
    };
    let time = utc_time(line.at);
    let level = line.level.as_str();
    let message = &line.message;
    format!("{time} {level:<5} {source:<6} {message}")
}

/// Unix epoch milliseconds as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn utc_time(at_ms: i64) -> String {
    let seconds = at_ms.div_euclid(1000);
    let millis = at_ms.rem_euclid(1000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (of_day / 3600, of_day % 3600 / 60, of_day % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// The proleptic Gregorian date of a day count from 1970-01-01 (Howard
/// Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A writer that keeps what it is given and fires `done` once it holds
/// `want` lines: an "interrupt" that comes after the lines a test expects
/// were printed (tests of `logs` and `dev`).
#[cfg(test)]
pub(super) struct LineWatch {
    pub(super) bytes: Vec<u8>,
    want: usize,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}

#[cfg(test)]
impl LineWatch {
    pub(super) fn new(want: usize, done: tokio::sync::oneshot::Sender<()>) -> Self {
        Self {
            bytes: Vec::new(),
            want,
            done: Some(done),
        }
    }

    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[cfg(test)]
impl Write for LineWatch {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        let lines = self.bytes.iter().filter(|byte| **byte == b'\n').count();
        if lines >= self.want {
            if let Some(done) = self.done.take() {
                let _ = done.send(());
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A log line from the runtime (tests).
#[cfg(test)]
pub(super) fn sample_line(seq: u64, message: &str) -> ExtensionLogLine {
    ExtensionLogLine {
        seq,
        at: 0,
        level: codeg_extension::api::logging::LogLevel::Info,
        source: LogSource::Log,
        message: message.to_string(),
    }
}

/// An answer with `lines`, the cursor after them (tests).
#[cfg(test)]
pub(super) fn sample_answer(lines: Vec<ExtensionLogLine>, next: u64, gap: bool) -> LogsResponse {
    LogsResponse {
        lines,
        next,
        gap,
        runtime: codeg_extension::runtime::RuntimeState::Running { pid: Some(42) },
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::route;
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use serde_json::json;

    use super::super::client::fake_client;
    use super::*;

    #[tokio::test]
    async fn logs_prints_lines_and_follows_with_the_cursor() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::LOGS,
            FakeReply::ok(sample_answer(
                vec![sample_line(1, "starting"), sample_line(2, "ready")],
                2,
                false,
            )),
        );
        server.reply(
            route::LOGS,
            FakeReply::ok(sample_answer(
                vec![sample_line(3, "board refreshed")],
                3,
                false,
            )),
        );
        // Anything after: nothing new.
        server.reply_always(
            route::LOGS,
            FakeReply::ok(sample_answer(Vec::new(), 3, false)),
        );
        let client = fake_client(&server).await;
        let instance: InstanceId = "acme.x".parse().expect("valid instance");

        let (done, interrupted) = tokio::sync::oneshot::channel();
        let mut out = LineWatch::new(3, done);
        let mut err: Vec<u8> = Vec::new();
        let code = follow_until(&client, &instance, false, &mut out, &mut err, async move {
            let _ = interrupted.await;
            130
        })
        .await
        .expect("followed");
        assert_eq!(code, 130);

        let text = out.text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "1970-01-01T00:00:00.000Z info  log    starting",
                "1970-01-01T00:00:00.000Z info  log    ready",
                "1970-01-01T00:00:00.000Z info  log    board refreshed",
            ]
        );
        assert!(err.is_empty());
        assert_eq!(
            server.bodies(route::LOGS),
            vec![
                json!({ "instance": "acme.x" }),
                json!({ "instance": "acme.x", "after": 2, "waitMs": MAX_LOG_WAIT_MS }),
            ]
        );
        assert_eq!(utc_time(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
        assert_eq!(utc_time(951_782_400_123), "2000-02-29T00:00:00.123Z");

        // --json: one ExtensionLogLine per line.
        let mut out: Vec<u8> = Vec::new();
        print_batch(
            &sample_answer(vec![sample_line(7, "x")], 7, false),
            true,
            &mut out,
            &mut std::io::sink(),
        );
        let back: ExtensionLogLine =
            serde_json::from_slice(out.trim_ascii_end()).expect("a log line");
        assert_eq!(back, sample_line(7, "x"));
    }

    #[tokio::test]
    async fn logs_reports_a_gap() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::LOGS,
            FakeReply::ok(sample_answer(vec![sample_line(40, "late")], 40, true)),
        );
        let client = fake_client(&server).await;
        let instance: InstanceId = "dev:acme.x".parse().expect("valid instance");

        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let code = show(&client, &instance, false, &mut out, &mut err)
            .await
            .expect("shown");
        assert_eq!(code, 0);
        let note = String::from_utf8_lossy(&err);
        assert!(note.contains("dropped"), "{note}");
        assert!(String::from_utf8_lossy(&out).contains("late"));
        assert_eq!(
            server.bodies(route::LOGS),
            vec![json!({ "instance": "dev:acme.x" })]
        );
    }

    #[test]
    fn logs_bad_instance_id_is_a_usage_error() {
        for raw in ["Not-An-Id", "dev:", "acme", "acme.x.y"] {
            let failure = instance_arg(raw).expect_err(raw);
            assert_eq!(failure.exit_code(), 2, "{raw}");
            assert_eq!(failure.code, "invalid_extension_id");
        }
        assert!(instance_arg("dev:acme.x").expect("dev link").is_dev());
        assert!(!instance_arg("acme.x").expect("install").is_dev());
    }
}
