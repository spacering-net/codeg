//! What the desktop app says when it cannot start.
//!
//! Setup runs before there is any window, and an error returned from it only
//! ends the process: the reason goes to the log and to a stderr nobody reads,
//! so to the person who opened Codeg nothing happens at all. A startup that
//! cannot go on says why in a native dialog instead, and quits once it is
//! closed.

use std::fmt::Write as _;
use std::path::Path;

use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use crate::db::error::DbError;

/// The most lines of an error the dialog shows. A migration error has a line
/// for every migration it is about, and a native dialog does not scroll; the
/// log has them all.
const MAX_ERROR_LINES: usize = 5;

/// Show `message` and quit when the dialog is closed. Does not block: setup
/// returns `Ok` right after, so that the event loop the dialog needs runs.
pub(crate) fn show_and_quit(app: &tauri::AppHandle, message: String) {
    let handle = app.clone();
    app.dialog()
        .message(dialog_text(&message, cfg!(target_os = "linux")))
        .title("Codeg")
        .kind(MessageDialogKind::Error)
        .show(move |_| handle.exit(1));
}

/// `message` as the native dialog can take it. The GTK backend panics on a NUL,
/// and hands the text to GTK as a printf format (`printf_format`), where a `%`
/// out of an error or a path would read arguments that are not there.
fn dialog_text(message: &str, printf_format: bool) -> String {
    let text = message.replace('\0', "");
    if printf_format {
        text.replace('%', "%%")
    } else {
        text
    }
}

/// The database at `db_path` could not be opened: why, where it is, and where
/// the log is (`None` when no log file is written). In English, since the
/// language setting is in that database.
pub(crate) fn database_message(error: &DbError, db_path: &Path, log_dir: Option<&Path>) -> String {
    let error = error.to_string();
    let lines: Vec<&str> = error.lines().collect();
    let shown = lines.len().min(MAX_ERROR_LINES);

    let mut message = String::from("Codeg could not open its database and has to close.\n\n");
    message.push_str(&lines[..shown].join("\n"));
    if lines.len() > shown {
        let _ = write!(message, "\n(and {} more)", lines.len() - shown);
    }
    let _ = write!(message, "\n\nDatabase: {}", db_path.display());
    if let Some(dir) = log_dir {
        let _ = write!(message, "\nLogs: {}", dir.display());
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_why_and_where() {
        let message = database_message(
            &DbError::Migration("no such table: folder".into()),
            Path::new("/data/codeg.db"),
            Some(Path::new("/data/logs")),
        );
        assert_eq!(
            message,
            "Codeg could not open its database and has to close.\n\n\
             migration error: no such table: folder\n\n\
             Database: /data/codeg.db\n\
             Logs: /data/logs"
        );
    }

    #[test]
    fn names_no_log_when_none_is_written() {
        let message = database_message(
            &DbError::Migration("broken".into()),
            Path::new("/data/codeg.db"),
            None,
        );
        assert!(message.ends_with("Database: /data/codeg.db"), "{message}");
    }

    #[test]
    fn the_dialog_text_is_safe_for_gtk() {
        assert_eq!(dialog_text("50%s\0 of /a%20b", true), "50%%s of /a%%20b");
        assert_eq!(dialog_text("50%s\0 of /a%20b", false), "50%s of /a%20b");
    }

    #[test]
    fn a_long_error_is_cut_short() {
        let lines = |n: usize| {
            let error = (1..=n)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            database_message(&DbError::Migration(error), Path::new("db"), None)
        };
        let fits = lines(MAX_ERROR_LINES);
        assert!(fits.contains("line 5\n\nDatabase"), "{fits}");
        let cut = lines(MAX_ERROR_LINES + 5);
        assert!(cut.contains("line 5\n(and 5 more)\n\nDatabase"), "{cut}");
        assert!(!cut.contains("line 6"), "{cut}");
    }
}
