//! `codeg-cli extension init` (extensions plan §9.2): a new extension from a
//! template — `codeg-extension.json`, `src/index.ts` written against
//! `@spacering-net/codeg-extension`, `package.json` and the esbuild script that bundles
//! `dist/` (dependencies bundled in, plan §3.1), `.gitignore`, README.
//! Offline. Stream C1.
//!
//! The templates are the files under `templates/` (`common/` for every
//! template, then `panel/`, `frame/`, `hook/`, `mcp/` or `theme/`; a file of
//! the template's own replaces the common one of the same path), embedded with
//! `include_str!`; `{{id}}`, `{{name}}`, `{{title}}`, `{{codeg}}` and
//! `{{sdk}}` are filled in. The id defaults to `local.<folder name>`
//! (lowercased, other characters as `-`) and must pass
//! `codeg_extension::ids::ExtensionId` parsing. A folder that is not empty is
//! refused unless `--force` (then existing files are kept and listed as
//! skipped).
//!
//! The project layout is the official examples' (`plan/deltas.md` D77): the
//! project root holds the sources and the manifest, and `npm run build`
//! writes the whole installable package to `dist/` (the manifest, static
//! folders, `src/index.ts` as `dist/dist/index.js`, `src/mcp/*.ts` as
//! `dist/mcp/*.js`, CommonJS; each `"ui": "frame"` panel's `src/<entry>`
//! page with its `.tsx`/`.ts` script and that script's CSS bundled and
//! inlined). `validate`, `pack` and
//! `dev` take `dist`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use codeg_extension::atomic;
use codeg_extension::ids::ExtensionId;
use codeg_protocol::cli_run::wire::Subtype;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::Failure;

use super::validate::print_json;
use super::{InitArgs, Template};

/// One file a template writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateFile {
    /// Its path in the new folder, `/`-separated.
    pub path: &'static str,
    /// Its text, with `{{id}}`, `{{name}}`, `{{title}}` placeholders.
    pub contents: &'static str,
}

/// The `@spacering-net/codeg-extension` version range a new extension
/// depends on: an SDK of host API 1.4 or later (the authoring skill's is
/// 1.5), whose mount calls are typed.
const SDK_SPEC: &str = "^1.4.2";

/// Overrides [`SDK_SPEC`], e.g. with a `file:` path to a local SDK tarball
/// (plan §11.9).
const SDK_SPEC_ENV: &str = "CODEG_EXT_SDK_SPEC";

/// The publisher of a default id (plan deltas D75: no dot in it).
const DEFAULT_PUBLISHER: &str = "local";

/// Every template's files.
const COMMON_FILES: &[TemplateFile] = &[
    TemplateFile {
        path: "package.json",
        contents: include_str!("templates/common/package.json"),
    },
    TemplateFile {
        path: "build.mjs",
        contents: include_str!("templates/common/build.mjs"),
    },
    TemplateFile {
        path: ".gitignore",
        contents: include_str!("templates/common/gitignore"),
    },
    TemplateFile {
        path: "README.md",
        contents: include_str!("templates/common/README.md"),
    },
];

/// The TypeScript settings, for the templates with sources.
const TSCONFIG: TemplateFile = TemplateFile {
    path: "tsconfig.json",
    contents: include_str!("templates/common/tsconfig.json"),
};

const PANEL_FILES: &[TemplateFile] = &[
    TemplateFile {
        path: "codeg-extension.json",
        contents: include_str!("templates/panel/codeg-extension.json"),
    },
    TemplateFile {
        path: "panels/main.json",
        contents: include_str!("templates/panel/panels/main.json"),
    },
    TemplateFile {
        path: "src/index.ts",
        contents: include_str!("templates/panel/src/index.ts"),
    },
];

/// An iframe panel in React with the SDK's UI kit. Its `package.json` adds
/// React to the common one's.
const FRAME_FILES: &[TemplateFile] = &[
    TemplateFile {
        path: "package.json",
        contents: include_str!("templates/frame/package.json"),
    },
    TemplateFile {
        path: "codeg-extension.json",
        contents: include_str!("templates/frame/codeg-extension.json"),
    },
    TemplateFile {
        path: "src/index.ts",
        contents: include_str!("templates/frame/src/index.ts"),
    },
    TemplateFile {
        path: "src/ui/main.html",
        contents: include_str!("templates/frame/src/ui/main.html"),
    },
    TemplateFile {
        path: "src/ui/main.tsx",
        contents: include_str!("templates/frame/src/ui/main.tsx"),
    },
    TemplateFile {
        path: "src/ui/main.css",
        contents: include_str!("templates/frame/src/ui/main.css"),
    },
];

const HOOK_FILES: &[TemplateFile] = &[
    TemplateFile {
        path: "codeg-extension.json",
        contents: include_str!("templates/hook/codeg-extension.json"),
    },
    TemplateFile {
        path: "src/index.ts",
        contents: include_str!("templates/hook/src/index.ts"),
    },
];

const MCP_FILES: &[TemplateFile] = &[
    TemplateFile {
        path: "codeg-extension.json",
        contents: include_str!("templates/mcp/codeg-extension.json"),
    },
    TemplateFile {
        path: "src/mcp/server.ts",
        contents: include_str!("templates/mcp/src/mcp/server.ts"),
    },
];

const THEME_FILES: &[TemplateFile] = &[TemplateFile {
    path: "codeg-extension.json",
    contents: include_str!("templates/theme/codeg-extension.json"),
}];

/// What `init` did (the `--json` output).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InitSummary {
    /// The extension's folder.
    dir: PathBuf,
    /// Its id.
    id: String,
    /// The template it started from.
    template: &'static str,
    /// Files written, `/`-separated.
    written: Vec<String>,
    /// Files that were there already and were kept.
    skipped: Vec<String>,
}

/// Runs `init`. Prints the files written and the next steps (`npm
/// install`, `npm run build`, `codeg-cli extension dev dist`).
pub fn run(_global: &GlobalArgs, args: &InitArgs) -> Result<i32, Failure> {
    let dir = args.dir.clone().unwrap_or_else(|| PathBuf::from("."));
    let sdk_spec = std::env::var(SDK_SPEC_ENV)
        .ok()
        .filter(|spec| !spec.trim().is_empty())
        .unwrap_or_else(|| SDK_SPEC.to_owned());
    let summary = init_into(
        &dir,
        args.template,
        args.id.as_deref(),
        args.force,
        &sdk_spec,
    )?;
    if args.json {
        print_json(&summary)?;
    } else {
        print_summary(&summary);
    }
    Ok(0)
}

/// Writes `template` into `dir` (created if missing). Blocking.
fn init_into(
    dir: &Path,
    template: Template,
    id: Option<&str>,
    force: bool,
    sdk_spec: &str,
) -> Result<InitSummary, Failure> {
    let id = match id {
        Some(id) => ExtensionId::new(id)
            .map_err(|error| Failure::usage("invalid_id", format!("--id: {error}")))?,
        None => {
            let Some(id) = default_id(dir) else {
                return Err(Failure::usage(
                    "id_required",
                    format!(
                        "no extension id can be made from the folder name of {}; give one with \
                         --id <publisher>.<name> (lowercase letters, digits and hyphens)",
                        dir.display()
                    ),
                ));
            };
            ExtensionId::new(&id)
                .map_err(|error| Failure::usage("invalid_id", error.to_string()))?
        }
    };

    let non_empty = match fs::read_dir(dir) {
        Ok(mut listing) => listing.next().is_some(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(io_failure(dir, &error)),
    };
    if non_empty && !force {
        return Err(Failure::usage(
            "folder_not_empty",
            format!(
                "{} is not empty; use an empty folder, or --force to add the template's files \
                 and keep the ones already there",
                dir.display()
            ),
        ));
    }
    fs::create_dir_all(dir).map_err(|error| io_failure(dir, &error))?;

    let title = title_for(id.name());
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    for file in template_files(template) {
        let target = file
            .path
            .split('/')
            .fold(dir.to_path_buf(), |path, segment| path.join(segment));
        if fs::symlink_metadata(&target).is_ok() {
            skipped.push(file.path.to_owned());
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| io_failure(parent, &error))?;
        }
        let contents = render_with(file.contents, id.as_str(), &title, sdk_spec);
        atomic::write_file(&target, contents.as_bytes())
            .map_err(|error| io_failure(&target, &error))?;
        written.push(file.path.to_owned());
    }

    Ok(InitSummary {
        dir: dir.to_path_buf(),
        id: id.to_string(),
        template: template_name(template),
        written,
        skipped,
    })
}

fn print_summary(summary: &InitSummary) {
    println!(
        "Created {} from the {} template in {}",
        summary.id,
        summary.template,
        summary.dir.display()
    );
    for path in &summary.written {
        println!("  wrote {path}");
    }
    for path in &summary.skipped {
        println!("  kept  {path} (already there)");
    }
    println!();
    println!("Next:");
    if summary.dir != Path::new(".") {
        println!("  cd {}", summary.dir.display());
    }
    println!("  npm install");
    println!("  npm run build                  # the package is dist/");
    println!("  codeg-cli extension dev dist   # load it into the running Codeg");
}

fn template_name(template: Template) -> &'static str {
    match template {
        Template::Panel => "panel",
        Template::Frame => "frame",
        Template::Hook => "hook",
        Template::Mcp => "mcp",
        Template::Theme => "theme",
    }
}

fn io_failure(path: &Path, error: &io::Error) -> Failure {
    Failure::new(
        Subtype::ErrorDuringExecution,
        "io_error",
        format!("cannot write {}: {error}", path.display()),
    )
}

/// The files of `template`, the common ones first; a file of the template's
/// own replaces the common one of the same path.
pub fn template_files(template: Template) -> Vec<TemplateFile> {
    let own: &[TemplateFile] = match template {
        Template::Panel => PANEL_FILES,
        Template::Frame => FRAME_FILES,
        Template::Hook => HOOK_FILES,
        Template::Mcp => MCP_FILES,
        Template::Theme => THEME_FILES,
    };
    let mut files = COMMON_FILES.to_vec();
    // A theme has no sources to type-check.
    if template != Template::Theme {
        files.push(TSCONFIG);
    }
    files.retain(|common| !own.iter().any(|file| file.path == common.path));
    files.extend_from_slice(own);
    files
}

/// The default id for a folder: `local.<name>`, or `None` when no valid id
/// can be made from it.
pub fn default_id(dir: &Path) -> Option<String> {
    let folder = match dir.file_name() {
        Some(name) => name.to_os_string(),
        // `.`, `..`, `/`: the name of the folder it stands for.
        None => {
            let absolute = std::env::current_dir().ok()?.join(dir);
            let resolved = absolute.canonicalize().unwrap_or(absolute);
            resolved.file_name()?.to_os_string()
        }
    };
    let folder = folder.to_str()?;
    let mut slug = String::new();
    for c in folder.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        return None;
    }
    ExtensionId::new(format!("{DEFAULT_PUBLISHER}.{slug}"))
        .ok()
        .map(|id| id.to_string())
}

/// `my-board` → `My Board`.
fn title_for(name: &str) -> String {
    name.split('-')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `contents` with the placeholders filled in.
pub fn render(contents: &str, id: &str, title: &str) -> String {
    render_with(contents, id, title, SDK_SPEC)
}

/// [`render`] with the SDK version range to depend on.
fn render_with(contents: &str, id: &str, title: &str, sdk_spec: &str) -> String {
    let name = id.split_once('.').map_or(id, |(_, name)| name);
    contents
        .replace("{{id}}", id)
        .replace("{{name}}", name)
        .replace("{{title}}", title)
        .replace("{{codeg}}", &codeg_range())
        .replace("{{sdk}}", &json_string_body(sdk_spec))
}

/// `>=<this Codeg's release>`: a new extension installs on the Codeg that
/// made it and on every later one. A pre-release suffix is dropped (the host
/// matches its pre-releases as their release anyway).
fn codeg_range() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let release = version.split(['-', '+']).next().unwrap_or(version);
    format!(">={release}")
}

/// `text` escaped for the inside of a JSON string: `{{sdk}}` sits in
/// package.json, and a `file:` path may hold `\` or `"`.
fn json_string_body(text: &str) -> String {
    let quoted = serde_json::Value::String(text.to_owned()).to_string();
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map(str::to_owned)
        .unwrap_or(quoted)
}

#[cfg(test)]
mod tests {
    use codeg_extension::manifest::{
        load_package, parse_manifest, HostCompat, PackagePath, PackageRules, VersionRange,
        MANIFEST_FILE_NAME,
    };
    use codeg_extension::tree_hash::ExecutableBits;

    use super::*;

    fn init(dir: &Path, template: Template) -> InitSummary {
        init_into(dir, template, Some("local.sample"), false, SDK_SPEC)
            .unwrap_or_else(|failure| panic!("init {template:?}: {}", failure.message))
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create dir");
        for entry in fs::read_dir(from).expect("read dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("copy");
            }
        }
    }

    /// What `npm run build` makes of the project: the package in `dist/`,
    /// with placeholder bundles and `dist/package.json`.
    fn fake_build(project: &Path) -> PathBuf {
        let dist = project.join("dist");
        fs::create_dir_all(&dist).expect("dist");
        fs::copy(
            project.join(MANIFEST_FILE_NAME),
            dist.join(MANIFEST_FILE_NAME),
        )
        .expect("copy manifest");
        fs::copy(project.join("README.md"), dist.join("README.md")).expect("copy readme");
        if project.join("panels").is_dir() {
            copy_tree(&project.join("panels"), &dist.join("panels"));
        }
        if project.join("src").join("index.ts").is_file() {
            fs::create_dir_all(dist.join("dist")).expect("dist/dist");
            fs::write(dist.join("dist").join("index.js"), "\"use strict\";\n").expect("bundle");
        }
        if project.join("src").join("mcp").join("server.ts").is_file() {
            fs::create_dir_all(dist.join("mcp")).expect("dist/mcp");
            fs::write(dist.join("mcp").join("server.js"), "\"use strict\";\n").expect("server");
        }
        // Each frame page, as if its script were bundled into it.
        if project.join("src").join("ui").join("main.html").is_file() {
            fs::create_dir_all(dist.join("ui")).expect("dist/ui");
            fs::copy(
                project.join("src").join("ui").join("main.html"),
                dist.join("ui").join("main.html"),
            )
            .expect("copy page");
        }
        // D87: name and version from the project, `files` = every entry.
        let project_package: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(project.join("package.json")).expect("package.json"),
        )
        .expect("package.json is JSON");
        let mut files: Vec<String> = fs::read_dir(&dist)
            .expect("read dist")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        files.sort();
        let dist_package = serde_json::json!({
            "name": project_package["name"],
            "version": project_package["version"],
            "files": files,
        });
        fs::write(
            dist.join("package.json"),
            serde_json::to_vec_pretty(&dist_package).expect("serialize"),
        )
        .expect("dist/package.json");
        dist
    }

    #[test]
    fn init_every_template_validates() {
        for template in [
            Template::Panel,
            Template::Frame,
            Template::Hook,
            Template::Mcp,
            Template::Theme,
        ] {
            let temp = tempfile::tempdir().expect("tempdir");
            let project = temp.path().join("sample");
            let summary = init(&project, template);
            assert!(summary.skipped.is_empty(), "{template:?}");
            assert!(summary.written.iter().any(|p| p == ".gitignore"));
            assert!(summary.written.iter().any(|p| p == MANIFEST_FILE_NAME));
            let package_json = fs::read_to_string(project.join("package.json")).expect("pkg");
            let package: serde_json::Value =
                serde_json::from_str(&package_json).expect("package.json is JSON");
            assert_eq!(package["name"], "sample");
            assert_eq!(
                package["devDependencies"]["@spacering-net/codeg-extension"],
                SDK_SPEC
            );
            // D87: no `"type": "module"`, or Node loads the CJS bundles as ESM.
            assert!(package.get("type").is_none(), "{template:?}");
            for file in template_files(template) {
                let text = fs::read_to_string(project.join(file.path)).expect("written file");
                assert!(!text.contains("{{"), "{template:?} {}: {text}", file.path);
                if file.path.ends_with(".json") {
                    serde_json::from_str::<serde_json::Value>(&text)
                        .unwrap_or_else(|error| panic!("{}: {error}", file.path));
                }
            }

            let dist = fake_build(&project);
            let loaded = load_package(
                &dist,
                ExecutableBits::FromDisk,
                &HostCompat::current(),
                &PackageRules::self_installed(),
            )
            .unwrap_or_else(|error| panic!("{template:?}: {error}"));
            assert_eq!(loaded.manifest.id.as_str(), "local.sample");
            assert!(
                loaded.warnings.is_empty(),
                "{template:?}: {:?}",
                loaded.warnings
            );
            // The build stops when package.json and the manifest disagree.
            assert_eq!(
                super::super::pack::npm_version_mismatch(&dist, &loaded.manifest.version),
                None,
                "{template:?}"
            );

            let summary = super::super::validate::validate_dir(&dist, true)
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            assert!(summary.ok, "{template:?}: {:?}", summary.issues);
            assert!(
                summary.method_problems.is_empty(),
                "{:?}",
                summary.method_problems
            );
        }
    }

    #[test]
    fn init_refuses_a_non_empty_folder_without_force() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("board");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("README.md"), "mine\n").expect("readme");

        let failure = init_into(&dir, Template::Panel, Some("acme.board"), false, SDK_SPEC)
            .expect_err("a non-empty folder is refused");
        assert_eq!(failure.subtype, Subtype::ErrorUsage);
        assert_eq!(failure.exit_code(), 2);
        assert!(!dir.join(MANIFEST_FILE_NAME).exists());

        let summary = init_into(&dir, Template::Panel, Some("acme.board"), true, SDK_SPEC)
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(summary.skipped, vec!["README.md".to_owned()]);
        assert!(summary.written.iter().any(|p| p == MANIFEST_FILE_NAME));
        assert_eq!(
            fs::read_to_string(dir.join("README.md")).expect("readme"),
            "mine\n"
        );
    }

    #[test]
    fn init_default_id_comes_from_the_folder_name() {
        assert_eq!(
            default_id(Path::new("/work/My Board")).as_deref(),
            Some("local.my-board")
        );
        assert_eq!(
            default_id(Path::new("projects/--Linear__Sync 2--")).as_deref(),
            Some("local.linear-sync-2")
        );
        assert_eq!(default_id(Path::new("/work/看板")), None);
        assert_eq!(default_id(Path::new("/work/___")), None);
        assert_eq!(title_for("my-board"), "My Board");

        // No id from the folder: --id is required (a usage error).
        let temp = tempfile::tempdir().expect("tempdir");
        let failure = init_into(
            &temp.path().join("看板"),
            Template::Panel,
            None,
            false,
            SDK_SPEC,
        )
        .expect_err("--id is required");
        assert_eq!(failure.code, "id_required");
        assert_eq!(failure.exit_code(), 2);

        let summary = init_into(
            &temp.path().join("My Board"),
            Template::Hook,
            None,
            false,
            SDK_SPEC,
        )
        .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(summary.id, "local.my-board");
        let manifest =
            fs::read(temp.path().join("My Board").join(MANIFEST_FILE_NAME)).expect("manifest");
        let manifest = parse_manifest(&manifest).expect("manifest parses");
        assert_eq!(manifest.id.as_str(), "local.my-board");
        assert_eq!(manifest.title.get("en"), Some("My Board"));

        let failure = init_into(
            &temp.path().join("other"),
            Template::Panel,
            Some("Acme.Board"),
            false,
            SDK_SPEC,
        )
        .expect_err("an invalid --id is refused");
        assert_eq!(failure.code, "invalid_id");
    }

    #[test]
    fn init_theme_template_runs_no_code() {
        assert!(!template_files(Template::Theme)
            .iter()
            .any(|file| file.path.ends_with(".ts") || file.path == "tsconfig.json"));
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("dusk");
        init(&project, Template::Theme);
        let manifest = parse_manifest(&fs::read(project.join(MANIFEST_FILE_NAME)).expect("read"))
            .expect("manifest parses");
        assert!(manifest.runtime.is_none());
        assert!(manifest.contributes.mcp.is_empty());
        assert!(manifest.contributes.agents.is_empty());
        assert!(manifest.contributes.tools.is_empty());
        assert!(!manifest.is_code());
        assert_eq!(manifest.contributes.themes.len(), 1);
        assert_eq!(manifest.contributes.terminal_themes.len(), 1);
    }

    #[test]
    fn init_render_fills_the_host_range_and_the_sdk_spec() {
        let range = render("{{codeg}}", "local.x", "X");
        let range = VersionRange::parse(&range).expect("a version range");
        assert!(range.matches(&HostCompat::current().version));

        assert_eq!(
            render("{{id}} {{name}} {{title}} {{sdk}}", "acme.board", "Board"),
            format!("acme.board board Board {SDK_SPEC}")
        );
        assert_eq!(
            render_with("\"{{sdk}}\"", "acme.board", "Board", "file:../sdk/sdk.tgz"),
            "\"file:../sdk/sdk.tgz\""
        );
        // A Windows path stays valid JSON.
        let rendered = render_with("\"{{sdk}}\"", "acme.board", "Board", "file:C:\\sdk\\a.tgz");
        let value: serde_json::Value = serde_json::from_str(&rendered).expect("JSON string");
        assert_eq!(value, "file:C:\\sdk\\a.tgz");
    }

    #[test]
    fn init_frame_template_draws_with_the_ui_kit() {
        let files = template_files(Template::Frame);
        // Its own package.json replaces the common one: one of each path.
        let mut paths: Vec<&str> = files.iter().map(|file| file.path).collect();
        paths.sort_unstable();
        let count = paths.len();
        paths.dedup();
        assert_eq!(paths.len(), count, "{paths:?}");

        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("board");
        init(&project, Template::Frame);
        let package: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(project.join("package.json")).expect("package.json"),
        )
        .expect("package.json is JSON");
        let common: serde_json::Value = serde_json::from_str(&render(
            include_str!("templates/common/package.json"),
            "local.sample",
            "Sample",
        ))
        .expect("common package.json is JSON");
        // The same scripts and tools as every template, plus React.
        assert_eq!(package["scripts"], common["scripts"]);
        for (name, range) in common["devDependencies"].as_object().expect("deps") {
            assert_eq!(&package["devDependencies"][name], range, "{name}");
        }
        for name in ["react", "react-dom", "@types/react", "@types/react-dom"] {
            assert!(package["devDependencies"][name].is_string(), "{name}");
        }

        let manifest = parse_manifest(&fs::read(project.join(MANIFEST_FILE_NAME)).expect("read"))
            .expect("manifest parses");
        let panel = &manifest.contributes.panels[0];
        assert_eq!(
            panel.entry.as_ref().map(PackagePath::as_str),
            Some("ui/main.html")
        );
        let script = fs::read_to_string(project.join("src/ui/main.tsx")).expect("script");
        assert!(script.contains(r#"from "@spacering-net/codeg-extension/ui""#));
        assert!(script.contains(r#"import "@spacering-net/codeg-extension/ui/styles.css""#));
        assert!(script.contains("await connect()"));
        // What the page asks the process for is what the process answers.
        let process = fs::read_to_string(project.join("src/index.ts")).expect("process");
        assert!(script.contains(r#"codeg.request<string>("greet""#));
        assert!(process.contains(r#"codeg.panels.handle("main", "greet""#));
        assert!(fs::read_to_string(project.join("src/ui/main.html"))
            .expect("page")
            .contains("</body>"));
        let tsconfig = fs::read_to_string(project.join("tsconfig.json")).expect("tsconfig");
        assert!(tsconfig.contains(r#""jsx": "react-jsx""#));
    }

    #[test]
    fn init_build_script_builds_frame_panels() {
        // The template's build turns every `"ui": "frame"` panel into one
        // self-contained page, before `dist/package.json` lists `dist/`.
        let script = include_str!("templates/common/build.mjs");
        let frames = script
            .find(r#"panel.ui === "frame""#)
            .expect("the build reads the frame panels from the manifest");
        let listing = script
            .find("const files = readdirSync(OUT)")
            .expect("dist/package.json lists dist/");
        assert!(frames < listing, "frames are built before the listing");
        assert!(script.contains(r#"platform: "browser""#));
        assert!(script.contains(r#"format: "iife""#));
        assert!(script.contains("</body>"));
        // A .tsx page script, and the CSS it imports inlined as a <style>.
        assert!(script.contains(r#"[".tsx", ".ts"]"#));
        assert!(
            script.contains("outfile:"),
            "imported CSS needs an output path"
        );
        assert!(script.contains(r#"output(".css")"#));
        assert!(script.contains("<style>"));
    }
}
