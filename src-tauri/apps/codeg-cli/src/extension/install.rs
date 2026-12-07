//! `codeg-cli extension install SOURCE [-y]` (extensions plan §9.2,
//! §10.3): two steps, like the install dialog. `route::INSTALL_PREVIEW`
//! stages the package on the runtime; the preview (title, version, source
//! label "not reviewed by Codeg" for self-installed ones, "runs code", the
//! grants and high-impact abilities, an existing install and the grant
//! differences, notes) is printed; the user agrees (or `-y`), and
//! `route::INSTALL_CONFIRM` installs exactly the staged bytes with the
//! preview's consent fingerprint; declining sends `route::PREVIEW_DISCARD`.
//! A refused confirm (`consent_mismatch`, `record_changed`,
//! `preview_expired`) tells the user to run the command again. The shared
//! prompt helpers are here (`update` and `dev` use them). Stream C2.

use std::io::{BufRead, IsTerminal, Write};

use codeg_extension::cli_wire::{
    error_code, ExistingChange, ExtensionPreview, InstallConfirmRequest, InstallConfirmResponse,
    InstallPreviewRequest, InstallPreviewResponse, PreviewDiscardRequest, SourceView,
};
use codeg_extension::grants::{AgentDistributionGrant, GrantDiff, GrantItem, GrantSet, HighImpact};
use codeg_extension::manifest::McpAgents;
use codeg_extension::text::{locale_eq, APP_LOCALES, FALLBACK_LOCALE};
use codeg_protocol::cli_run::wire::Subtype;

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
            print_preview(preview, json);
            ask_consent(preview, yes)
        },
        json,
        &mut std::io::stdout(),
    )
    .await
}

/// Prints `preview` the way the install dialog shows it.
pub fn print_preview(preview: &ExtensionPreview, json: bool) {
    write_preview(
        preview,
        json,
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
        return Err(Failure::usage(
            "confirmation_required",
            format!(
                "{question} — there is no terminal to ask on: run the command again with -y \
                 to agree to what is printed above"
            ),
        )
        .with_next_steps(["add -y (--yes) to agree without being asked".to_string()]));
    }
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
    } else if !installed.enabled {
        line.push_str(" (disabled)");
    }
    text_line(out, &line);
}

/// [`print_preview`] with the locale and streams given: JSON goes to `out`
/// as one line, the text for people to `err` (stdout keeps the result).
pub(super) fn write_preview(
    preview: &ExtensionPreview,
    json: bool,
    locale: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) {
    if json {
        json_line(out, preview);
        return;
    }
    let _ = err.write_all(render_preview(preview, locale).as_bytes());
    let _ = err.flush();
}

/// The preview as text: what it is, what it does to an existing install
/// and how its grants changed (first), where it comes from, whether it runs
/// code, every grant, the high-impact ones, the notes.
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
    let mut text = lines.join("\n");
    text.push('\n');
    text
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
        let mut command = mcp.command.clone();
        for arg in &mcp.args {
            command.push(' ');
            command.push_str(arg);
        }
        let agents = match &mcp.agents {
            McpAgents::All => "all agents".to_string(),
            McpAgents::Only(list) => list.join(", "),
        };
        let mut line = format!("  MCP server {id}: {command} (for {agents})");
        if !mcp.env_keys.is_empty() {
            line.push_str(&format!(" env {}", joined(&mcp.env_keys)));
        }
        lines.push(line);
    }
    for agent in &grants.agents {
        let id = &agent.id;
        let how = distribution_label(&agent.distribution);
        lines.push(format!("  agent {id}: {how}"));
    }
    for tool in &grants.tools {
        let id = &tool.id;
        let description = tool.description.resolve(locale);
        lines.push(format!("  tool {id}: {description}"));
    }
    lines
}

fn distribution_label(distribution: &AgentDistributionGrant) -> String {
    match distribution {
        AgentDistributionGrant::Npx { package, .. } => format!("npx {package}"),
        AgentDistributionGrant::Uvx { package, .. } => format!("uvx {package}"),
        AgentDistributionGrant::Binary { platforms } => format!(
            "downloaded binary for {} platform(s), pinned by sha256",
            platforms.len()
        ),
        AgentDistributionGrant::Bundled { node, binary, .. } => match node {
            Some(script) => format!("bundled, run with node {script}"),
            None => format!("bundled binary for {} platform(s)", binary.len()),
        },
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
    use std::collections::BTreeSet;

    use codeg_extension::grants::{McpGrant, ToolGrant, GRANTS_FORMAT};
    use codeg_extension::ids::{ConsentSha256, ContentSha256};
    use codeg_extension::text::LocalizedText;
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

    use codeg_extension::cli_wire::{route, ExistingInstall};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use codeg_extension::text::LocalizedText;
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
                write_preview(preview, false, "en", &mut std::io::sink(), &mut shown);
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
        write_preview(&preview, true, "en", &mut out, &mut std::io::sink());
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
}
