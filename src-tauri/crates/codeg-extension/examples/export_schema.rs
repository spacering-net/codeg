//! Writes the extension contract's JSON Schemas.
//!
//! ```text
//! cargo run -p codeg-extension --example export_schema            # into this package's schema/
//! cargo run -p codeg-extension --example export_schema -- <dir>   # into <dir>
//! ```
//!
//! Without an argument the files go to `schema/` next to this package's
//! `Cargo.toml`, wherever the command runs from; commit them there. A test
//! fails while the committed files differ from what the code generates.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(codeg_extension::schema::committed_schema_dir);
    match codeg_extension::schema::write_schema_files(&dir) {
        Ok(paths) => {
            for path in paths {
                println!("{}", path.display());
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "export_schema: cannot write into {}: {error}",
                dir.display()
            );
            ExitCode::FAILURE
        }
    }
}
