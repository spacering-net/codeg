//! `codeg-cli extension …` (extensions plan §9.2, §9.3, §11.4.1 "CLI 在线命令",
//! "MCP 启动器").
//!
//! ```text
//! codeg-cli extension init [DIR] [--template panel|hook|mcp|theme] [--id ID]   (offline)
//! codeg-cli extension validate DIR [--official]                                (offline)
//! codeg-cli extension pack DIR [-o FILE] [--npm TARBALL]                       (offline)
//! codeg-cli extension dev DIR [-y] [--no-follow]
//! codeg-cli extension logs ID [-f]
//! codeg-cli extension emit DIR|ID EVENT [--data JSON]
//! codeg-cli extension request DIR|ID PANEL NAME [--input JSON]
//! codeg-cli extension install SOURCE [-y]
//! codeg-cli extension update ID [-y]
//! codeg-cli extension list
//! codeg-cli extension uninstall ID [-y]
//! codeg-cli extension mcp-launch        (hidden: Codeg starts it for an agent)
//! ```
//!
//! Every command takes `--json` (except `mcp-launch`). The offline ones
//! (`init`, `validate`, `pack`; stream C1) use only `codeg-extension` and
//! never look for a runtime. The online ones (C2) find the runtime the way
//! every `codeg-cli` command does (`connect`), check that it serves
//! extensions (`cli_wire::CLI_CAPABILITY`) and talk to it through
//! [`client::HostClient`] with the `cli_wire` types. `mcp-launch` reads its
//! descriptor from `CODEG_EXT_MCP_LAUNCH` and relays stdio to Codeg's relay
//! endpoint; it never uses the discovery files.
//!
//! Handlers return `Ok(exit code)` or a [`Failure`], which [`dispatch`]
//! prints in the command's format.

// Skeleton (wave 0): the handlers do not use their arguments or the
// helpers yet. Drop this once C1 and C2 have no NOT_IMPLEMENTED left.
#![allow(dead_code)]

pub mod client;
pub mod dev;
pub mod emit;
pub mod init;
pub mod install;
pub mod list;
pub mod logs;
pub mod mcp_launch;
pub mod pack;
pub mod request;
pub mod uninstall;
pub mod update;
pub mod validate;

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use codeg_protocol::cli_run::wire::Subtype;

use crate::args::{GlobalArgs, OutputFormat};
use crate::connect::Env;
use crate::render::{Output, RunRef};
use crate::Failure;

#[derive(Args, Debug, Clone)]
pub struct ExtensionArgs {
    #[command(subcommand)]
    pub action: ExtensionAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ExtensionAction {
    /// Start a new extension from a template: manifest, src/index.ts and an
    /// esbuild script.
    Init(InitArgs),
    /// Check a package offline: manifest, files, size limits, grants and
    /// fingerprints, the host API methods it calls.
    Validate(ValidateArgs),
    /// Pack a package: the zip to upload to SRN, or check what `npm pack`
    /// made; prints its contentSha256.
    Pack(PackArgs),
    /// Load a folder into the running Codeg as a development extension
    /// (dev:<id>) and follow its log; Ctrl-C unlinks it.
    Dev(DevArgs),
    /// Show an extension's log.
    Logs(LogsArgs),
    /// Deliver an event to an extension, as if it happened.
    Emit(EmitArgs),
    /// Call a panel's request handler of an extension.
    Request(RequestArgs),
    /// Install an extension: an npm package, a GitHub reference, a directory
    /// or an archive URL on the runtime's machine.
    Install(InstallArgs),
    /// Update an installed extension from its source.
    Update(UpdateArgs),
    /// The installed extensions and development links.
    List(ListArgs),
    /// Remove an installed extension with its data and secrets.
    Uninstall(UninstallArgs),
    /// Started by Codeg for an agent: relays one extension MCP server.
    #[command(name = "mcp-launch", hide = true)]
    McpLaunch,
}

/// What `init` starts from.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum Template {
    /// A panel with a process answering its requests.
    #[default]
    Panel,
    /// Hooks (prompt and permission) and an event.
    Hook,
    /// An MCP server for agents.
    Mcp,
    /// A theme and a terminal color scheme (no code).
    Theme,
}

#[derive(Args, Debug, Clone)]
pub struct InitArgs {
    /// The folder to create the extension in (default: the current one; it
    /// must be empty unless --force).
    #[arg(value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// What to start from.
    #[arg(long, value_enum, value_name = "TEMPLATE", default_value_t = Template::Panel)]
    pub template: Template,

    /// The extension id, <publisher>.<name> (default: from the folder name).
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Write into a folder that is not empty (existing files are kept).
    #[arg(long)]
    pub force: bool,

    /// Print JSON instead of lines.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ValidateArgs {
    /// The package folder (it holds codeg-extension.json).
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,

    /// Also apply the official channel's size limits.
    #[arg(long)]
    pub official: bool,

    /// Print JSON instead of a report.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct PackArgs {
    /// The package folder (it holds codeg-extension.json).
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,

    /// Where to write the zip (default: <id>-<version>.zip in the current
    /// directory).
    #[arg(short = 'o', long, value_name = "FILE", conflicts_with = "npm")]
    pub out: Option<PathBuf>,

    /// Check this `npm pack` tarball instead of making a zip: it must hold
    /// every file the extension needs to run.
    #[arg(long, value_name = "TARBALL")]
    pub npm: Option<PathBuf>,

    /// Print JSON instead of lines.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct DevArgs {
    /// The folder to load, on the runtime's machine (relative paths are taken
    /// from the current directory when the runtime is on this machine).
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,

    /// Trust the folder without asking (its grants are printed).
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Link and return instead of following the log (the link stays until
    /// `codeg-cli extension dev` is run again or Codeg restarts).
    #[arg(long)]
    pub no_follow: bool,

    /// Print JSON lines instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct LogsArgs {
    /// The extension: <publisher>.<name>, or dev:<publisher>.<name>.
    #[arg(value_name = "ID")]
    pub id: String,

    /// Keep printing new lines until interrupted.
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// Print JSON lines instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct EmitArgs {
    /// A linked development folder, or an extension id (dev:<id> for a link).
    #[arg(value_name = "DIR|ID")]
    pub target: String,

    /// The event, e.g. turn.completed.
    #[arg(value_name = "EVENT")]
    pub event: String,

    /// The event's payload as JSON, or @FILE.
    #[arg(long, value_name = "JSON", default_value = "{}")]
    pub data: String,

    /// Print JSON instead of a line.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct RequestArgs {
    /// A linked development folder, or an extension id (dev:<id> for a link).
    #[arg(value_name = "DIR|ID")]
    pub target: String,

    /// The panel's id in the manifest.
    #[arg(value_name = "PANEL")]
    pub panel: String,

    /// The request's name.
    #[arg(value_name = "NAME")]
    pub name: String,

    /// The request's input as JSON, or @FILE.
    #[arg(long, value_name = "JSON")]
    pub input: Option<String>,

    /// Print JSON instead of the result.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct InstallArgs {
    /// npm:@scope/pkg[@version|@tag], github:owner/repo[/dir][#ref], a GitHub
    /// URL, an archive URL (#sha256=… optional), or an absolute directory on
    /// the runtime's machine.
    #[arg(value_name = "SOURCE")]
    pub source: String,

    /// Agree to the grants without asking (they are printed).
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UpdateArgs {
    /// The installed extension, <publisher>.<name>.
    #[arg(value_name = "ID")]
    pub id: String,

    /// Agree to changed grants without asking (they are printed).
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ListArgs {
    /// Print JSON instead of a table.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UninstallArgs {
    /// The installed extension, <publisher>.<name>.
    #[arg(value_name = "ID")]
    pub id: String,

    /// Do not ask for confirmation.
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Print JSON instead of a line.
    #[arg(long)]
    pub json: bool,
}

impl ExtensionAction {
    /// Whether the command prints JSON (`--json`).
    pub fn json(&self) -> bool {
        match self {
            ExtensionAction::Init(a) => a.json,
            ExtensionAction::Validate(a) => a.json,
            ExtensionAction::Pack(a) => a.json,
            ExtensionAction::Dev(a) => a.json,
            ExtensionAction::Logs(a) => a.json,
            ExtensionAction::Emit(a) => a.json,
            ExtensionAction::Request(a) => a.json,
            ExtensionAction::Install(a) => a.json,
            ExtensionAction::Update(a) => a.json,
            ExtensionAction::List(a) => a.json,
            ExtensionAction::Uninstall(a) => a.json,
            ExtensionAction::McpLaunch => false,
        }
    }

    /// Why the command does not go with `--standalone` (a server that ends
    /// with the command), if it does not.
    pub fn standalone_conflict(&self) -> Option<&'static str> {
        match self {
            ExtensionAction::Init(_) | ExtensionAction::Validate(_) | ExtensionAction::Pack(_) => {
                Some("this command works offline, without a server")
            }
            ExtensionAction::Dev(_) => Some(
                "a --standalone server ends with its command, so a development link would end \
                 with it",
            ),
            ExtensionAction::Logs(a) if a.follow => {
                Some("a --standalone server ends with its command, so there is no log to follow")
            }
            ExtensionAction::McpLaunch => Some("mcp-launch is started by Codeg for an agent"),
            _ => None,
        }
    }
}

/// Runs `codeg-cli extension …` and returns the exit code.
pub async fn dispatch(global: &GlobalArgs, args: ExtensionArgs, env: &Env) -> i32 {
    let format = if args.action.json() {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    };
    let result = match &args.action {
        ExtensionAction::Init(a) => init::run(global, a),
        ExtensionAction::Validate(a) => validate::run(global, a),
        ExtensionAction::Pack(a) => pack::run(global, a),
        ExtensionAction::Dev(a) => dev::run(global, a, env).await,
        ExtensionAction::Logs(a) => logs::run(global, a, env).await,
        ExtensionAction::Emit(a) => emit::run(global, a, env).await,
        ExtensionAction::Request(a) => request::run(global, a, env).await,
        ExtensionAction::Install(a) => install::run(global, a, env).await,
        ExtensionAction::Update(a) => update::run(global, a, env).await,
        ExtensionAction::List(a) => list::run(global, a, env).await,
        ExtensionAction::Uninstall(a) => uninstall::run(global, a, env).await,
        ExtensionAction::McpLaunch => mcp_launch::run().await,
    };
    match result {
        Ok(code) => code,
        Err(failure) => {
            let out = Output::new(format, global);
            out.failure(&failure, &RunRef::default());
            failure.exit_code()
        }
    }
}

/// The failure of a skeleton handler.
pub fn not_implemented(stream: &str) -> Failure {
    Failure::new(
        Subtype::ErrorDuringExecution,
        "not_implemented",
        format!("this `codeg-cli extension` command is not implemented yet ({stream})"),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "C2: pending"]
    fn extension_subcommands_parse() {
        // `codeg-cli extension install npm:@a/b -y --json`, `logs acme.x -f`,
        // `emit ./dir turn.completed --data '{}'`, `request dev:acme.x board
        // refresh` parse into the matching ExtensionAction with their
        // arguments; `extension` alone is a usage error (exit 2).
    }

    #[test]
    #[ignore = "C2: pending"]
    fn extension_is_a_subcommand_not_a_prompt() {
        // `codeg-cli extension list` is the subcommand; `codeg-cli run
        // extension` and `codeg-cli -p extension` still send the word as a
        // prompt.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn extension_mcp_launch_is_hidden_and_takes_no_arguments() {
        // `extension --help` does not list mcp-launch; `extension mcp-launch
        // x` is a usage error.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn extension_standalone_refuses_long_lived_and_offline_commands() {
        // --standalone with dev, logs -f, mcp-launch, init, validate and pack
        // is a usage error naming why; with install and list it parses.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn extension_failures_print_in_the_command_format() {
        // A failing handler with --json prints the result object on stdout
        // and the message on stderr; the exit code is the failure's.
    }
}
