//! `codeg-cli extension init` (extensions plan §9.2): a new extension from a
//! template — `codeg-extension.json`, `src/index.ts` written against
//! `@codeg/extension`, `package.json` and the esbuild script that bundles
//! `dist/` (dependencies bundled in, plan §3.1), `.gitignore`, README.
//! Offline. Stream C1.
//!
//! The templates are the files under `templates/` (`common/` for every
//! template, then `panel/`, `hook/`, `mcp/` or `theme/`), embedded with
//! `include_str!`; `{{id}}`, `{{name}}` and `{{title}}` are filled in. The
//! id defaults to `local.<folder name>` (lowercased, other characters as
//! `-`) and must pass `codeg_extension::ids::ExtensionId` parsing. A folder
//! that is not empty is refused unless `--force` (then existing files are
//! kept and listed as skipped).

use std::path::Path;

use crate::args::GlobalArgs;
use crate::Failure;

use super::{not_implemented, InitArgs, Template};

/// One file a template writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateFile {
    /// Its path in the new folder, `/`-separated.
    pub path: &'static str,
    /// Its text, with `{{id}}`, `{{name}}`, `{{title}}` placeholders.
    pub contents: &'static str,
}

/// Runs `init`. Prints the files written and the next steps (`npm
/// install`, `npm run build`, `codeg-cli extension dev .`).
pub fn run(global: &GlobalArgs, args: &InitArgs) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (global, args);
    Err(not_implemented("C1"))
}

/// The files of `template`, the common ones first.
pub fn template_files(template: Template) -> Vec<TemplateFile> {
    // NOT_IMPLEMENTED(C1)
    let _ = template;
    Vec::new()
}

/// The default id for a folder: `local.<name>`, or `None` when no valid id
/// can be made from it.
pub fn default_id(dir: &Path) -> Option<String> {
    // NOT_IMPLEMENTED(C1)
    let _ = dir;
    None
}

/// `contents` with the placeholders filled in.
pub fn render(contents: &str, id: &str, title: &str) -> String {
    // NOT_IMPLEMENTED(C1)
    let _ = (id, title);
    contents.to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "C1: pending"]
    fn init_every_template_validates() {
        // For each Template: write it into a temp dir, add the dist/ the
        // build would make (or skip the runtime file check), and
        // `codeg_extension::manifest::load_package` accepts it.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn init_refuses_a_non_empty_folder_without_force() {
        // A folder with a file: usage failure; with --force the file is kept
        // and listed as skipped.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn init_default_id_comes_from_the_folder_name() {
        // `My Board` → local.my-board; a name with nothing usable → None and
        // --id is required.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn init_theme_template_runs_no_code() {
        // The theme template's manifest has no runtime, mcp, agents or tools:
        // `Manifest::is_code` is false.
    }
}
