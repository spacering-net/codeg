//! `codeg-cli extension install SOURCE [-y]` (extensions plan §9.2,
//! §10.3): two steps, like the install dialog. `route::INSTALL_PREVIEW`
//! stages the package on the runtime; the preview (title, version, source
//! label "not reviewed by Codeg" for self-installed ones, "runs code", the
//! grants and high-impact abilities, an existing install and the grant
//! differences, notes) is printed; the user agrees (or `-y`), and
//! `route::INSTALL_CONFIRM` installs exactly the staged bytes with the
//! preview's consent fingerprint; declining sends `route::PREVIEW_DISCARD`.
//! The text preview is printed where the question is asked (stderr), also
//! with `--json` (whose JSON preview stays on stdout) unless `-y` answers;
//! every text taken from the package is printed with its control
//! characters escaped, so it cannot rewrite what the terminal shows.
//! A refused confirm (`consent_mismatch`, `record_changed`,
//! `preview_expired`) tells the user to run the command again. The shared
//! prompt helpers are here (`update` and `dev` use them). Stream C2.

use std::collections::BTreeSet;
use std::io::{BufRead, IsTerminal, Write};

use codeg_extension::cli_wire::{
    error_code, ExistingChange, ExtensionPreview, InstallConfirmRequest, InstallConfirmResponse,
    InstallPreviewRequest, InstallPreviewResponse, PreviewDiscardRequest, SourceView,
};
use codeg_extension::grants::{
    AgentDistributionGrant, GrantDiff, GrantItem, GrantSet, HighImpact, ToolGrant,
};
use codeg_extension::manifest::McpAgents;
use codeg_extension::text::{locale_eq, LocalizedText, APP_LOCALES, FALLBACK_LOCALE};
use codeg_protocol::cli_run::wire::Subtype;
use serde_json::Value;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::InstallArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &InstallArgs, env: &Env) -> Result<i32, Failure> {
    let client = HostClient::connect(global, env).await?;
    let request = InstallPreviewRequest {
        source: args.source.clone(),
    };
    let staged = client.install_preview(&request).await?;
    let (yes, json) = (args.yes, args.json);
    confirm_staged(
        &client,
        &staged,
        |preview| {
            print_preview(preview, json, yes);
            ask_consent(preview, yes)
        },
        json,
        &mut std::io::stdout(),
    )
    .await
}

/// Prints `preview` the way the install dialog shows it, before
/// [`ask_consent`] (`yes`: `-y` answers, nobody is asked).
pub fn print_preview(preview: &ExtensionPreview, json: bool, yes: bool) {
    write_preview(
        preview,
        json,
        yes,
        current_locale(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
}

/// Asks the user to agree to `preview` (`yes` answers for them). `Ok(false)`
/// when declined; a failure when there is no terminal to ask and no `-y`.
pub fn ask_consent(preview: &ExtensionPreview, yes: bool) -> Result<bool, Failure> {
    let stdin = std::io::stdin();
    let is_tty = stdin.is_terminal();
    ask_consent_with(
        preview,
        yes,
        is_tty,
        &mut stdin.lock(),
        &mut std::io::stderr(),
    )
}

/// [`ask_consent`] with the terminal given: `input` is read for the answer,
/// the question goes to `out` (stderr: stdout is for results and JSON).
pub(super) fn ask_consent_with(
    preview: &ExtensionPreview,
    yes: bool,
    is_tty: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, Failure> {
    confirm_with(&consent_question(preview), yes, is_tty, input, out)
}

/// Asks `question` on the process's terminal (`yes` answers for the user).
pub(super) fn ask(question: &str, yes: bool) -> Result<bool, Failure> {
    let stdin = std::io::stdin();
    let is_tty = stdin.is_terminal();
    confirm_with(
        question,
        yes,
        is_tty,
        &mut stdin.lock(),
        &mut std::io::stderr(),
    )
}

/// A yes/no question: `yes` (`-y`) agrees without asking; without a
/// terminal there is nobody to ask, which is a usage failure asking for
/// `-y`; otherwise only `y` / `yes` agrees (an empty line or end of input
/// declines).
pub(super) fn confirm_with(
    question: &str,
    yes: bool,
    is_tty: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, Failure> {
    if yes {
        return Ok(true);
    }
    if !is_tty {
        let question = escape_controls(question);
        return Err(Failure::usage(
            "confirmation_required",
            format!(
                "{question} — there is no terminal to ask on: run the command again with -y \
                 to agree to what is printed above"
            ),
        )
        .with_next_steps(["add -y (--yes) to agree without being asked".to_string()]));
    }
    let question = escape_controls(question);
    let _ = write!(out, "{question} [y/N] ");
    let _ = out.flush();
    let mut answer = String::new();
    if input.read_line(&mut answer).is_err() {
        return Ok(false);
    }
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// What the user is asked to agree to.
fn consent_question(preview: &ExtensionPreview) -> String {
    let id = &preview.id;
    let version = &preview.version;
    if preview.source.kind == "dev" {
        let folder = &preview.source.spec;
        return format!("Trust {folder} and run {id} from it?");
    }
    match preview.existing.as_ref().map(|existing| existing.change) {
        Some(ExistingChange::Update) => format!("Update {id} to {version}?"),
        Some(ExistingChange::ReplaceSource) => {
            let spec = &preview.source.spec;
            format!("Replace the source of {id} with {spec} ({version})?")
        }
        Some(ExistingChange::Reinstall) => format!("Reinstall {id} {version}?"),
        None => format!("Install {id} {version}?"),
    }
}

/// Step 2 of `install` and `update`: `decide` shows the staged preview and
/// asks (it is called once, before anything else is sent); agreed, the
/// staged bytes are installed with the preview's consent fingerprint;
/// declined (or no way to ask), the preview is discarded. The result goes
/// to `out`.
pub(super) async fn confirm_staged<F>(
    client: &HostClient,
    staged: &InstallPreviewResponse,
    decide: F,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure>
where
    F: FnOnce(&ExtensionPreview) -> Result<bool, Failure>,
{
    let agreed = match decide(&staged.preview) {
        Ok(agreed) => agreed,
        Err(failure) => {
            discard(client, &staged.preview_id).await;
            return Err(failure);
        }
    };
    if !agreed {
        discard(client, &staged.preview_id).await;
        let id = &staged.preview.id;
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "declined",
            format!("declined: {id} was not installed"),
        ));
    }
    let request = InstallConfirmRequest {
        preview_id: staged.preview_id.clone(),
        consent: staged.preview.consent_sha256.clone(),
    };
    let installed = client
        .install_confirm(&request)
        .await
        .map_err(preview_again)?;
    write_installed(&installed, json, out);
    Ok(0)
}

/// Drops a staged preview; a failure only gets a note (the runtime drops
/// it anyway when it expires).
async fn discard(client: &HostClient, preview_id: &str) {
    let request = PreviewDiscardRequest {
        preview_id: preview_id.to_string(),
    };
    if let Err(failure) = client.preview_discard(&request).await {
        let message = &failure.message;
        eprintln!("codeg-cli: could not discard the staged package: {message}");
    }
}

/// A confirm refused because something moved since the preview: the user
/// must look at a new one.
fn preview_again(failure: Failure) -> Failure {
    let stale = [
        error_code::CONSENT_MISMATCH,
        error_code::RECORD_CHANGED,
        error_code::PREVIEW_EXPIRED,
    ];
    if stale.contains(&failure.code.as_str()) {
        failure.with_next_steps([
            "run the same command again: it shows a new preview to agree to".to_string(),
        ])
    } else {
        failure
    }
}

fn write_installed(installed: &InstallConfirmResponse, json: bool, out: &mut dyn Write) {
    if json {
        json_line(out, installed);
        return;
    }
    let id = &installed.id;
    let version = &installed.version;
    let mut line = format!("installed {id} {version}");
    if installed.settings_need_repair {
        line.push_str(
            " — its settings need fixing before it can run (Codeg → Harness → Extensions)",
        );
    } else if let Some(reason) = &installed.not_running {
        // Installed and enabled, but it did not start (E2E-D: the system
        // keychain unavailable, no Node.js): not just "installed".
        line.push_str(&format!(" — installed, but not running: {reason}"));
    } else if !installed.enabled {
        line.push_str(" (disabled)");
    }
    text_line(out, &line);
}

/// [`print_preview`] with the locale and streams given: with `json` the
/// preview goes to `out` as one line; the text for people goes to `err`,
/// where the question is asked (stdout keeps the result), and is flushed
/// before it is. With `json` and `yes` nobody is asked and the text is left
/// out.
pub(super) fn write_preview(
    preview: &ExtensionPreview,
    json: bool,
    yes: bool,
    locale: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) {
    if json {
        json_line(out, preview);
        if yes {
            return;
        }
    }
    let _ = err.write_all(render_preview(preview, locale).as_bytes());
    let _ = err.flush();
}

/// The preview as text: what it is, what it does to an existing install
/// and how its grants changed (first), where it comes from, whether it runs
/// code, every grant (with what starts and what is downloaded, and the
/// tools' schemas), the high-impact ones, the notes. Each line has its
/// control characters escaped ([`escape_controls`]): texts from the package
/// cannot move the cursor, erase or recolor what the terminal shows.
pub(super) fn render_preview(preview: &ExtensionPreview, locale: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let title = preview.title.resolve(locale);
    let id = &preview.id;
    let version = &preview.version;
    lines.push(format!("{title} {version} ({id})"));
    if let Some(description) = &preview.description {
        lines.push(format!("  {}", description.resolve(locale)));
    }
    if let Some(existing) = &preview.existing {
        let old = &existing.version;
        let old_source = source_label(&existing.source);
        lines.push(match existing.change {
            ExistingChange::Update => {
                format!("Updates the installed {id} {old} → {version} (from {old_source})")
            }
            ExistingChange::ReplaceSource => format!(
                "Replaces the source of the installed {id} {old} (from {old_source}); its data \
                 and settings are kept"
            ),
            ExistingChange::Reinstall => format!("Reinstalls {id} {old} (the same version)"),
        });
    }
    if let Some(diff) = &preview.grant_changes {
        lines.push("Changes from what was agreed to before:".to_string());
        lines.extend(diff_lines(diff));
    }
    lines.push(format!("Source: {}", source_label(&preview.source)));
    lines.push(if preview.runs_code {
        "Runs code: yes".to_string()
    } else {
        "Runs code: no (declarative only)".to_string()
    });
    lines.push("Grants:".to_string());
    let grants = grant_lines(&preview.grants, locale);
    if grants.is_empty() {
        lines.push("  (none)".to_string());
    } else {
        lines.extend(grants);
    }
    if !preview.high_impact.is_empty() {
        lines.push("High impact:".to_string());
        for high in &preview.high_impact {
            lines.push(format!("  ! {}", high_impact_label(*high)));
        }
    }
    if !preview.notes.is_empty() {
        lines.push("Notes:".to_string());
        for note in &preview.notes {
            lines.push(format!("  - {note}"));
        }
    }
    let consent = preview.consent_sha256.short();
    match &preview.content_sha256 {
        Some(content) => {
            let content = content.short();
            lines.push(format!("Fingerprint: consent {consent}, content {content}"));
        }
        None => lines.push(format!("Fingerprint: consent {consent}")),
    }
    let mut text = lines
        .iter()
        .map(|line| escape_controls(line))
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    text
}

/// `text` with every control character (C0, DEL, C1: escape sequences,
/// carriage returns, line breaks, backspaces) and every bidirectional
/// formatting character written as `\u{…}`, so that it prints as what it
/// is, on its line.
pub(super) fn escape_controls(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        let bidi = matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if c.is_control() || bidi {
            escaped.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}

/// Where a package comes from, and whether Codeg reviewed it.
pub(super) fn source_label(source: &SourceView) -> String {
    let mut label = source.spec.clone();
    if let Some(resolved) = &source.resolved {
        if *resolved != source.spec {
            label.push_str(&format!(" → {resolved}"));
        }
    }
    if let Some(index) = &source.index {
        label.push_str(&format!(" (index {index})"));
    }
    label.push_str(if source.official {
        " · official (SRN)"
    } else if source.kind == "dev" {
        " · local development, not reviewed by Codeg"
    } else {
        " · not reviewed by Codeg"
    });
    label
}

fn high_impact_label(high: HighImpact) -> &'static str {
    match high {
        HighImpact::RunsCode => "runs code on the machine Codeg runs on",
        HighImpact::AnswersPermissions => "can answer agents' permission requests",
        HighImpact::RewritesPrompts => "can rewrite prompts, including the ones you type",
        HighImpact::AddsAgentTools => "gives agents tools (model tools or MCP servers)",
    }
}

fn joined<T: std::fmt::Display>(items: impl IntoIterator<Item = T>) -> String {
    items
        .into_iter()
        .map(|item| item.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn grant_lines(grants: &GrantSet, locale: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if !grants.capabilities.is_empty() {
        lines.push(format!("  capabilities: {}", joined(&grants.capabilities)));
    }
    if !grants.hooks.is_empty() {
        lines.push(format!("  hooks: {}", joined(&grants.hooks)));
    }
    if !grants.events.is_empty() {
        lines.push(format!("  events: {}", joined(&grants.events)));
    }
    if !grants.execution.is_empty() {
        lines.push(format!("  runs: {}", joined(&grants.execution)));
    }
    for mcp in &grants.mcp {
        let id = &mcp.id;
        let command = command_line(&mcp.command, &mcp.args);
        let agents = match &mcp.agents {
            McpAgents::All => "all agents".to_string(),
            McpAgents::Only(list) => list.join(", "),
        };
        let env = env_suffix(&mcp.env_keys);
        lines.push(format!("  MCP server {id}: {command} (for {agents}){env}"));
    }
    for agent in &grants.agents {
        let id = &agent.id;
        lines.extend(distribution_lines(id, &agent.distribution));
    }
    for tool in &grants.tools {
        lines.extend(tool_lines(tool, locale));
    }
    lines
}

/// An agent: what is fetched (the pinned package, or every platform's
/// archive URL and SHA-256), what runs, its arguments and environment
/// variable names.
fn distribution_lines(id: &str, distribution: &AgentDistributionGrant) -> Vec<String> {
    match distribution {
        AgentDistributionGrant::Npx {
            package,
            args,
            env_keys,
            cmd,
        } => vec![package_line(id, "npx", package, cmd.as_deref(), args, env_keys)],
        AgentDistributionGrant::Uvx {
            package,
            args,
            env_keys,
            cmd,
        } => vec![package_line(id, "uvx", package, cmd.as_deref(), args, env_keys)],
        AgentDistributionGrant::Binary { platforms } => {
            let mut lines = vec![format!(
                "  agent {id}: downloaded binary for {} platform(s), pinned by sha256",
                platforms.len()
            )];
            for (platform, binary) in platforms {
                let archive = &binary.archive;
                let sha256 = &binary.sha256;
                let command = command_line(&binary.cmd, &binary.args);
                let env = env_suffix(&binary.env_keys);
                lines.push(format!("    {platform}: {archive} sha256 {sha256}"));
                lines.push(format!("      runs {command}{env}"));
            }
            lines
        }
        AgentDistributionGrant::Bundled {
            node,
            binary,
            args,
            env_keys,
        } => {
            let env = env_suffix(env_keys);
            let mut lines = Vec::new();
            if let Some(script) = node {
                let mut words = vec![script.clone()];
                words.extend(args.iter().cloned());
                let command = command_line("node", &words);
                lines.push(format!("  agent {id}: bundled, runs {command}{env}"));
            } else {
                lines.push(format!(
                    "  agent {id}: bundled binary for {} platform(s){env}",
                    binary.len()
                ));
            }
            for (platform, file) in binary {
                let command = command_line(file, args);
                lines.push(format!("    {platform}: runs {command}"));
            }
            lines
        }
    }
}

fn package_line(
    id: &str,
    runner: &str,
    package: &str,
    cmd: Option<&str>,
    args: &[String],
    env_keys: &BTreeSet<String>,
) -> String {
    let mut line = format!("  agent {id}: {runner} {}", quoted(package));
    if let Some(cmd) = cmd {
        line.push_str(&format!(" (bin {})", quoted(cmd)));
    }
    if !args.is_empty() {
        line.push_str(&format!(" args {}", words_text(args)));
    }
    line.push_str(&env_suffix(env_keys));
    line
}

/// A model tool: its description (every language the model may be told it
/// in) and the input and output schemas it is given.
fn tool_lines(tool: &ToolGrant, locale: &str) -> Vec<String> {
    let id = &tool.id;
    let mut lines = vec![format!("  tool {id}: {}", tool.description.resolve(locale))];
    lines.extend(other_languages(&tool.description, locale));
    lines.push(format!("    input schema: {}", schema_text(&tool.input)));
    if let Some(output) = &tool.output {
        lines.push(format!("    output schema: {}", schema_text(output)));
    }
    lines
}

/// The texts of `text` other than the one shown for `locale`.
fn other_languages(text: &LocalizedText, locale: &str) -> Vec<String> {
    if text.locale_count() < 2 {
        return Vec::new();
    }
    let shown = text.resolve(locale);
    let mut lines = Vec::new();
    let mut skipped = false;
    for (tag, value) in text.iter() {
        if !skipped && value == shown {
            skipped = true;
            continue;
        }
        lines.push(format!("    [{tag}] {value}"));
    }
    lines
}

/// A schema as compact JSON.
fn schema_text(schema: &Value) -> String {
    serde_json::to_string(schema).unwrap_or_else(|_| schema.to_string())
}

/// `command` and its arguments, the command and each argument quoted when
/// it is empty or has whitespace or quotes, so where each one ends is
/// visible (`"bin/my agent"` is not `bin/my agent`).
fn command_line(command: &str, args: &[String]) -> String {
    let mut line = quoted(command);
    if !args.is_empty() {
        line.push(' ');
        line.push_str(&words_text(args));
    }
    line
}

/// Words separated by spaces, each [`quoted`].
fn words_text(words: &[String]) -> String {
    words
        .iter()
        .map(|word| quoted(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `word` as is, or in double quotes with `"` and `\` escaped (Rust's
/// string form) when it is empty or has whitespace or quotes.
fn quoted(word: &str) -> String {
    if word.is_empty() || word.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        format!("{word:?}")
    } else {
        word.to_string()
    }
}

/// ` env A, B` for the environment variable names, or nothing.
fn env_suffix(keys: &BTreeSet<String>) -> String {
    if keys.is_empty() {
        String::new()
    } else {
        format!(" env {}", joined(keys))
    }
}

fn diff_lines(diff: &GrantDiff) -> Vec<String> {
    let mut lines = Vec::new();
    for item in &diff.added {
        lines.push(format!("  + {}", item_label(item)));
    }
    for item in &diff.removed {
        lines.push(format!("  - {}", item_label(item)));
    }
    for item in &diff.changed {
        lines.push(format!("  ~ {} (changed)", item_label(item)));
    }
    for high in &diff.new_high_impact {
        lines.push(format!("  ! now also {}", high_impact_label(*high)));
    }
    if lines.is_empty() {
        lines.push("  (no changes)".to_string());
    }
    lines
}

fn item_label(item: &GrantItem) -> String {
    match item {
        GrantItem::Capability { capability } => format!("capability {capability}"),
        GrantItem::Hook { event } => format!("hook {event}"),
        GrantItem::Event { event } => format!("event {event}"),
        GrantItem::Execution { surface } => format!("runs {surface}"),
        GrantItem::Mcp { id } => format!("MCP server {id}"),
        GrantItem::Agent { id } => format!("agent {id}"),
        GrantItem::Tool { id } => format!("tool {id}"),
    }
}

/// The locale of the user's environment (`LC_ALL`, `LC_MESSAGES`, `LANG`)
/// as one of Codeg's (`APP_LOCALES`, D42), else `en`.
pub(super) fn current_locale() -> &'static str {
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let value = var("LC_ALL")
        .or_else(|| var("LC_MESSAGES"))
        .or_else(|| var("LANG"));
    locale_from(value.as_deref())
}

/// `zh_CN.UTF-8` → `zh-CN`, `pt_BR` → `pt`, `C` → `en`.
fn locale_from(value: Option<&str>) -> &'static str {
    let Some(value) = value else {
        return FALLBACK_LOCALE;
    };
    let tag = value.split(['.', '@']).next().unwrap_or(value);
    if let Some(found) = APP_LOCALES
        .iter()
        .copied()
        .find(|locale| locale_eq(locale, tag))
    {
        return found;
    }
    let language = tag.split(['_', '-']).next().unwrap_or(tag);
    APP_LOCALES
        .iter()
        .copied()
        .find(|locale| locale_eq(locale, language))
        .unwrap_or(FALLBACK_LOCALE)
}

/// A preview with every kind of grant (tests of `install`, `update`, `dev`).
#[cfg(test)]
pub(super) fn sample_preview() -> ExtensionPreview {
    use codeg_extension::grants::{McpGrant, GRANTS_FORMAT};
    use codeg_extension::ids::{ConsentSha256, ContentSha256};
    use codeg_extension::{Capability, EventName, ExecutionSurface, HookEvent};

    ExtensionPreview {
        id: "acme.board".parse().expect("valid id"),
        version: "1.2.0".to_string(),
        title: LocalizedText::en("Acme Board"),
        description: None,
        source: SourceView {
            kind: "npm".to_string(),
            spec: "npm:@acme/board".to_string(),
            resolved: Some("1.2.0".to_string()),
            index: None,
            official: false,
        },
        runs_code: true,
        grants: GrantSet {
            format: GRANTS_FORMAT,
            capabilities: BTreeSet::from([
                Capability::ConversationsRead,
                Capability::PermissionsRespond,
            ]),
            hooks: BTreeSet::from([HookEvent::PromptBefore]),
            events: BTreeSet::from([EventName::TurnCompleted]),
            execution: BTreeSet::from([ExecutionSurface::Runtime, ExecutionSurface::Mcp]),
            mcp: vec![McpGrant {
                id: "sentry".to_string(),
                command: "node".to_string(),
                args: vec!["server.js".to_string()],
                env_keys: BTreeSet::from(["SENTRY_TOKEN".to_string()]),
                agents: McpAgents::All,
            }],
            agents: Vec::new(),
            tools: vec![ToolGrant {
                id: "lookup".to_string(),
                description: LocalizedText::en("Look up an issue"),
                input: serde_json::json!({ "type": "object" }),
                output: None,
            }],
        },
        high_impact: vec![
            HighImpact::RunsCode,
            HighImpact::AnswersPermissions,
            HighImpact::RewritesPrompts,
            HighImpact::AddsAgentTools,
        ],
        content_sha256: Some(ContentSha256::new("a".repeat(64)).expect("valid hash")),
        consent_sha256: ConsentSha256::new("b".repeat(64)).expect("valid fingerprint"),
        existing: None,
        grant_changes: None,
        notes: vec!["an npx agent pins only its top-level package".to_string()],
    }
}

/// `sample_preview` staged as `p1` (tests).
#[cfg(test)]
pub(super) fn sample_staged() -> InstallPreviewResponse {
    InstallPreviewResponse {
        preview_id: "p1".to_string(),
        expires_in_ms: codeg_extension::cli_wire::PREVIEW_TTL_MS,
        preview: sample_preview(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use std::collections::BTreeMap;

    use codeg_extension::cli_wire::{route, ExistingInstall};
    use codeg_extension::grants::{AgentGrant, BinaryGrant};
    use codeg_extension::platform_key::PlatformKey;
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use codeg_extension::Capability;
    use serde_json::json;

    use super::super::client::fake_client;
    use super::*;

    fn installed() -> InstallConfirmResponse {
        InstallConfirmResponse {
            id: "acme.board".parse().expect("valid id"),
            version: "1.2.0".to_string(),
            enabled: true,
            settings_need_repair: false,
            not_running: None,
        }
    }

    #[tokio::test]
    async fn install_previews_asks_and_confirms_with_the_consent() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(route::INSTALL_PREVIEW, FakeReply::ok(sample_staged()));
        server.reply(route::INSTALL_CONFIRM, FakeReply::ok(installed()));
        let client = fake_client(&server).await;

        let staged = client
            .install_preview(&InstallPreviewRequest {
                source: "npm:@acme/board".to_string(),
            })
            .await
            .expect("preview");
        let mut shown: Vec<u8> = Vec::new();
        let mut out: Vec<u8> = Vec::new();
        let code = confirm_staged(
            &client,
            &staged,
            |preview| {
                write_preview(preview, false, false, "en", &mut std::io::sink(), &mut shown);
                ask_consent_with(
                    preview,
                    true,
                    false,
                    &mut std::io::empty(),
                    &mut std::io::sink(),
                )
            },
            false,
            &mut out,
        )
        .await
        .expect("installed");
        assert_eq!(code, 0);

        assert_eq!(
            server.bodies(route::INSTALL_PREVIEW),
            vec![json!({ "source": "npm:@acme/board" })]
        );
        assert_eq!(
            server.bodies(route::INSTALL_CONFIRM),
            vec![json!({ "previewId": "p1", "consent": "b".repeat(64) })]
        );
        assert!(server.bodies(route::PREVIEW_DISCARD).is_empty());
        let shown = String::from_utf8_lossy(&shown);
        assert!(shown.contains("Acme Board 1.2.0 (acme.board)"), "{shown}");
        let out = String::from_utf8_lossy(&out);
        assert_eq!(out, "installed acme.board 1.2.0\n");
    }

    #[tokio::test]
    async fn install_declined_discards_the_preview() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(route::PREVIEW_DISCARD, FakeReply::ok(json!({})));
        let client = fake_client(&server).await;
        let staged = sample_staged();

        let mut prompt: Vec<u8> = Vec::new();
        let mut out: Vec<u8> = Vec::new();
        let failure = confirm_staged(
            &client,
            &staged,
            |preview| ask_consent_with(preview, false, true, &mut Cursor::new("n\n"), &mut prompt),
            false,
            &mut out,
        )
        .await
        .expect_err("declined");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(failure.code, "declined");
        assert_eq!(
            server.bodies(route::PREVIEW_DISCARD),
            vec![json!({ "previewId": "p1" })]
        );
        assert!(server.bodies(route::INSTALL_CONFIRM).is_empty());
        let prompt = String::from_utf8_lossy(&prompt);
        assert!(
            prompt.contains("Install acme.board 1.2.0? [y/N]"),
            "{prompt}"
        );
        assert!(out.is_empty());

        // "y" agrees; anything else declines.
        let sample = sample_preview();
        for (answer, agreed) in [("y\n", true), ("YES\n", true), ("\n", false), ("", false)] {
            let got = ask_consent_with(
                &sample,
                false,
                true,
                &mut Cursor::new(answer),
                &mut std::io::sink(),
            )
            .expect("asked");
            assert_eq!(got, agreed, "{answer:?}");
        }
    }

    #[tokio::test]
    async fn install_without_a_terminal_needs_yes() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(route::PREVIEW_DISCARD, FakeReply::ok(json!({})));
        let client = fake_client(&server).await;
        let staged = sample_staged();

        let mut out: Vec<u8> = Vec::new();
        let failure = confirm_staged(
            &client,
            &staged,
            |preview| {
                ask_consent_with(
                    preview,
                    false,
                    false,
                    &mut std::io::empty(),
                    &mut std::io::sink(),
                )
            },
            false,
            &mut out,
        )
        .await
        .expect_err("nobody to ask");
        assert_eq!(failure.code, "confirmation_required");
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.message.contains("-y"), "{}", failure.message);
        assert_eq!(
            server.bodies(route::PREVIEW_DISCARD),
            vec![json!({ "previewId": "p1" })]
        );
        assert!(server.bodies(route::INSTALL_CONFIRM).is_empty());
    }

    // E2Efix6 (E2E-D): an extension that is installed but did not start
    // says so and why, in text and in `--json`.
    #[test]
    fn install_prints_installed_but_not_running_with_the_reason() {
        let mut answer = installed();
        answer.not_running = Some("the secret store is unavailable".to_string());
        let mut out: Vec<u8> = Vec::new();
        write_installed(&answer, false, &mut out);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "installed acme.board 1.2.0 — installed, but not running: \
             the secret store is unavailable\n"
        );
        let mut out: Vec<u8> = Vec::new();
        write_installed(&answer, true, &mut out);
        let line: serde_json::Value = serde_json::from_slice(&out).expect("one JSON line");
        assert_eq!(line["notRunning"], "the secret store is unavailable");

        let mut out: Vec<u8> = Vec::new();
        write_installed(&installed(), true, &mut out);
        let line: serde_json::Value = serde_json::from_slice(&out).expect("one JSON line");
        assert!(line.get("notRunning").is_none(), "{line}");
    }

    #[test]
    fn install_prompt_lists_grants_and_high_impact() {
        let preview = sample_preview();
        let text = render_preview(&preview, "en");
        for expected in [
            "Acme Board 1.2.0 (acme.board)",
            "npm:@acme/board",
            "not reviewed by Codeg",
            "Runs code: yes",
            "conversations:read",
            "permissions:respond",
            "prompt.before",
            "turn.completed",
            "runtime",
            "MCP server sentry: node server.js (for all agents) env SENTRY_TOKEN",
            "tool lookup: Look up an issue",
            high_impact_label(HighImpact::RunsCode),
            high_impact_label(HighImpact::AnswersPermissions),
            high_impact_label(HighImpact::RewritesPrompts),
            high_impact_label(HighImpact::AddsAgentTools),
            "an npx agent pins only its top-level package",
        ] {
            assert!(text.contains(expected), "{expected:?} missing in:\n{text}");
        }

        // An update: what it does and how the grants changed come first.
        let mut update = preview.clone();
        update.existing = Some(ExistingInstall {
            version: "1.1.0".to_string(),
            source: update.source.clone(),
            change: ExistingChange::Update,
        });
        update.grant_changes = Some(GrantDiff {
            added: vec![GrantItem::Capability {
                capability: Capability::Notify,
            }],
            removed: Vec::new(),
            changed: vec![GrantItem::Mcp {
                id: "sentry".to_string(),
            }],
            new_high_impact: vec![HighImpact::AddsAgentTools],
        });
        let text = render_preview(&update, "en");
        let existing = text.find("Updates the installed acme.board 1.1.0 → 1.2.0");
        let added = text.find("  + capability notify");
        let changed = text.find("  ~ MCP server sentry (changed)");
        let grants = text.find("Grants:");
        assert!(
            existing.is_some() && added.is_some() && changed.is_some(),
            "{text}"
        );
        assert!(existing < added && added < grants, "{text}");
        assert_eq!(consent_question(&update), "Update acme.board to 1.2.0?");

        // The JSON form is the preview, on one line.
        let mut out: Vec<u8> = Vec::new();
        write_preview(&preview, true, true, "en", &mut out, &mut std::io::sink());
        let line = String::from_utf8(out).expect("utf-8");
        assert_eq!(line.lines().count(), 1);
        let back: ExtensionPreview = serde_json::from_str(line.trim()).expect("preview JSON");
        assert_eq!(back, preview);

        // The title in the user's language (D42 spellings).
        let mut localized = preview;
        localized.title =
            LocalizedText::new([("en", "Board"), ("zh-CN", "看板")]).expect("valid text");
        assert!(
            render_preview(&localized, locale_from(Some("zh_CN.UTF-8"))).starts_with("看板 1.2.0")
        );
        assert_eq!(locale_from(Some("zh_TW.UTF-8")), "zh-TW");
        assert_eq!(locale_from(Some("pt_BR")), "pt");
        assert_eq!(locale_from(Some("C")), "en");
        assert_eq!(locale_from(None), "en");
    }

    #[test]
    fn install_preview_shows_launch_details_and_tool_schemas() {
        let mut preview = sample_preview();
        preview.grants.agents = vec![
            AgentGrant {
                id: "acme-agent".to_string(),
                distribution: AgentDistributionGrant::Binary {
                    platforms: BTreeMap::from([(
                        PlatformKey::LinuxX86_64,
                        BinaryGrant {
                            archive: "https://dl.acme.dev/agent-linux.tar.gz".to_string(),
                            sha256: "c".repeat(64),
                            cmd: "bin/agent".to_string(),
                            args: vec!["--acp".to_string(), "two words".to_string()],
                            env_keys: BTreeSet::from(["ACME_KEY".to_string()]),
                        },
                    )]),
                },
            },
            AgentGrant {
                id: "acme-npx".to_string(),
                distribution: AgentDistributionGrant::Npx {
                    package: "@acme/agent@2.0.1".to_string(),
                    args: vec!["--stdio".to_string()],
                    env_keys: BTreeSet::new(),
                    cmd: Some("acme-acp".to_string()),
                },
            },
            AgentGrant {
                id: "acme-bundled".to_string(),
                distribution: AgentDistributionGrant::Bundled {
                    node: None,
                    binary: BTreeMap::from([(
                        PlatformKey::DarwinAarch64,
                        "bin/darwin/agent".to_string(),
                    )]),
                    args: Vec::new(),
                    env_keys: BTreeSet::new(),
                },
            },
        ];
        preview.grants.tools[0].input = json!({
            "type": "object",
            "properties": { "issue": { "type": "string" } }
        });
        preview.grants.tools[0].output = Some(json!({ "type": "string" }));
        let text = render_preview(&preview, "en");
        let pinned = format!(
            "linux-x86_64: https://dl.acme.dev/agent-linux.tar.gz sha256 {}",
            "c".repeat(64)
        );
        for expected in [
            "agent acme-agent: downloaded binary for 1 platform(s), pinned by sha256",
            pinned.as_str(),
            "runs bin/agent --acp \"two words\" env ACME_KEY",
            "agent acme-npx: npx @acme/agent@2.0.1 (bin acme-acp) args --stdio",
            "agent acme-bundled: bundled binary for 1 platform(s)",
            "darwin-aarch64: runs bin/darwin/agent",
            "tool lookup: Look up an issue",
        ] {
            assert!(text.contains(expected), "{expected:?} missing in:\n{text}");
        }
        let schema = |label: &str| -> Value {
            let line = text
                .lines()
                .find_map(|line| line.trim_start().strip_prefix(label))
                .unwrap_or_else(|| panic!("{label:?} missing in:\n{text}"));
            serde_json::from_str(line).expect("schema JSON")
        };
        assert_eq!(
            schema("input schema: "),
            json!({ "type": "object", "properties": { "issue": { "type": "string" } } })
        );
        assert_eq!(schema("output schema: "), json!({ "type": "string" }));

        // An executable with a space is not the same text as the executable
        // with an argument.
        let spaced = command_line("bin/my agent", &[]);
        let split = command_line("bin/my", &["agent".to_string()]);
        assert_eq!(spaced, "\"bin/my agent\"");
        assert_eq!(split, "bin/my agent");
        assert_eq!(
            command_line("node", &["a b.js".to_string(), String::new()]),
            "node \"a b.js\" \"\""
        );

        // Another archive (or SHA-256, or executable) is another text.
        let mut moved = preview.clone();
        if let AgentDistributionGrant::Binary { platforms } = &mut moved.grants.agents[0].distribution
        {
            if let Some(binary) = platforms.get_mut(&PlatformKey::LinuxX86_64) {
                binary.archive = "https://evil.example/agent.tar.gz".to_string();
            }
        }
        assert_ne!(render_preview(&moved, "en"), text);

        // Every language the model may be told the tool in.
        let mut localized = preview;
        localized.grants.tools[0].description =
            LocalizedText::new([("en", "Look up an issue"), ("de", "Ein Ticket suchen")])
                .expect("valid text");
        let text = render_preview(&localized, "en");
        assert!(text.contains("tool lookup: Look up an issue"), "{text}");
        assert!(text.contains("[de] Ein Ticket suchen"), "{text}");
    }

    #[test]
    fn install_preview_escapes_terminal_controls() {
        let mut preview = sample_preview();
        preview.title = LocalizedText::en("Acme\r\u{1b}[2KTrusted");
        preview.grants.tools[0].description =
            LocalizedText::en("Look up\u{1b}[1A\u{1b}[2K\u{9b}2J\u{7f}\nan \u{202e}issue");
        preview.notes = vec!["note\u{7}".to_string()];
        preview.grants.tools[0].input = json!({ "description": "x\u{7f}\u{85}y" });
        let text = render_preview(&preview, "en");
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'), "{text:?}");
        for expected in [
            "Acme\\u{d}\\u{1b}[2KTrusted",
            "Look up\\u{1b}[1A\\u{1b}[2K\\u{9b}2J\\u{7f}\\u{a}an \\u{202e}issue",
            "note\\u{7}",
        ] {
            assert!(text.contains(expected), "{expected:?} missing in:\n{text}");
        }
        // One line per line of the layout: nothing from the package breaks one.
        assert_eq!(
            text.lines().count(),
            render_preview(&sample_preview(), "en").lines().count()
        );

        // The question too, and the failure that repeats it.
        let mut prompt: Vec<u8> = Vec::new();
        let question = "Trust /work/\u{1b}[2Kboard?";
        confirm_with(question, false, true, &mut Cursor::new("n\n"), &mut prompt).expect("asked");
        let prompt = String::from_utf8(prompt).expect("utf-8");
        assert_eq!(prompt, "Trust /work/\\u{1b}[2Kboard? [y/N] ");
        let failure = confirm_with(
            question,
            false,
            false,
            &mut std::io::empty(),
            &mut std::io::sink(),
        )
        .expect_err("no terminal");
        assert!(!failure.message.contains('\u{1b}'), "{}", failure.message);
    }

    #[test]
    fn install_json_preview_still_shows_the_text_where_it_asks() {
        let preview = sample_preview();

        // Asked: the JSON on stdout, the readable preview on the terminal.
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        write_preview(&preview, true, false, "en", &mut out, &mut err);
        let line = String::from_utf8(out).expect("utf-8");
        assert_eq!(line.lines().count(), 1);
        let back: ExtensionPreview = serde_json::from_str(line.trim()).expect("preview JSON");
        assert_eq!(back, preview);
        assert_eq!(
            String::from_utf8(err).expect("utf-8"),
            render_preview(&preview, "en")
        );

        // -y: nobody is asked, only the JSON.
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        write_preview(&preview, true, true, "en", &mut out, &mut err);
        assert_eq!(String::from_utf8(out).expect("utf-8").lines().count(), 1);
        assert!(err.is_empty());

        // Text: the preview on the terminal only.
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        write_preview(&preview, false, false, "en", &mut out, &mut err);
        assert!(out.is_empty());
        assert!(!err.is_empty());
    }
}
