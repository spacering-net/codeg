/**
 * The words of a trust card, in the user's language.
 *
 * What Claude Code, Codex and Pi ask before they open a folder is asked by
 * Codeg in their place, in their English (`trust/claude.rs`,
 * `drivers/codex/trust.rs`, `drivers/pi/trust.rs`): a fixed set of texts, some
 * naming a path or a list. Each is a message under `WorkspaceTrust.card.text`,
 * and a text that is none of these is shown as it came.
 */

/** The English of each text; `{…}` is what it names. */
export const TRUST_TEXTS = {
  // Codex: the folder.
  codexFolderTitle: "Trust this folder?",
  codexFolderDetail:
    "Codex can read, edit, and run files here, subject to your permission settings. Folder settings can run code automatically, even without a model request. Continue only if you trust these files. Your trust decision will be saved.",
  codexTrust: "Trust and continue",
  codexRestricted: "Open restricted",
  codexRestrictedDetail:
    "Config, hooks, and exec policies from untrusted folders stay disabled. Opening will not change saved trust.",
  // Codex: hooks.
  codexHooksTitle: "Hooks need review",
  codexHooksDetail: "Hooks can run outside the sandbox after you trust them.",
  codexTrustHooks: "Trust all and continue",
  codexSkipHooks: "Continue without trusting (hooks won't run)",
  // Claude Code: the folder.
  claudeFolderTitle: "Is this a directory you created or one you trust?",
  claudeFolderDetail:
    "Claude Code'll be able to read, edit, and execute files here. Files here can run code and change settings without asking.",
  claudeHomeDetail:
    "This is your home folder, so Yes lasts for this session only.",
  claudeRepoDetail:
    "This folder is part of the repository at: {root}. Saying yes trusts that whole repository, including anything added there later, and its settings can run commands.",
  claudeGuide: "Security guide: {url}",
  claudeTrustRepo: "Yes, I trust this folder and its repository",
  claudeTrust: "Yes, I trust this folder",
  claudeExit: "No, exit",
  claudeHooks: "Hooks that run commands, declared in {source}: {names}",
  claudeHelpers:
    "Commands run on the session's behalf (auth / header helpers), declared in {source}: {names}",
  claudeEnv: "Environment variables, declared in {source}: {names}",
  claudeAllow: "Pre-approved tools, declared in {source}: {names}",
  claudeDirs: "Access to more directories, declared in {source}: {names}",
  claudeServers: "MCP servers, declared in .mcp.json: {names}",
  claudeSkills:
    "Skills, commands and agents that load and can run commands, in .claude/: {names}",
  // Claude Code: a project's MCP server.
  claudeMcpTitle: "New MCP server found in this project: {name}",
  claudeMcpDetail:
    "MCP servers may execute code or access system resources. All tool calls require approval. Learn more in the MCP documentation: {url}",
  claudeMcpSession:
    "Your MCP server choices apply to this session only (workspace not explicitly trusted).",
  claudeMcpAll: "Use this and all future MCP servers in this project",
  claudeMcpYes: "Use this MCP server",
  claudeMcpNo: "Continue without using this MCP server",
  // Claude Code: imports from outside the folder.
  claudeImportsTitle: "Allow external CLAUDE.md file imports?",
  claudeImportsDetail:
    "This project's CLAUDE.md or .claude/rules imports files outside the current working directory. Never allow this for third-party repositories.",
  claudeImportsWarning:
    "Important: Only use Claude Code with files you trust. Accessing untrusted files may pose security risks",
  claudeImportsYes: "Yes, allow external imports",
  claudeImportsNo: "No, disable external imports",
  // Pi.
  piTitle: "Trust project folder?",
  piDetail:
    "This allows pi to load .pi settings and resources, install missing project packages, and execute project extensions.",
  piTrust: "Trust",
  piTrustParent: "Trust parent folder ({path})",
  piTrustSession: "Trust (this session only)",
  piDeny: "Do not trust",
  piDenySession: "Do not trust (this session only)",
} as const

/** What a named thing itself can say: `{source}` and `{names}` above. */
export const TRUST_VALUE_TEXTS = {
  legacyCopy: "{file} (legacy copy)",
  andMore: "{names} and {count} more",
} as const

export type TrustTextKey =
  | keyof typeof TRUST_TEXTS
  | keyof typeof TRUST_VALUE_TEXTS

type Values = Record<string, string>
type Translate = (key: TrustTextKey, values: Values) => string
type Matcher = { key: TrustTextKey; pattern: RegExp }

function matchers(texts: Partial<Record<TrustTextKey, string>>): Matcher[] {
  return Object.entries(texts).map(([key, text]) => ({
    key: key as TrustTextKey,
    pattern: new RegExp(
      `^${text
        .split(/(\{\w+\})/)
        .map((part) =>
          /^\{\w+\}$/.test(part)
            ? `(?<${part.slice(1, -1)}>.+?)`
            : part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
        )
        .join("")}$`,
      "s"
    ),
  }))
}

const TEXTS = matchers(TRUST_TEXTS)
const VALUE_TEXTS = matchers(TRUST_VALUE_TEXTS)

function translated(
  text: string,
  among: Matcher[],
  translate: Translate
): string {
  for (const { key, pattern } of among) {
    const match = pattern.exec(text)
    if (!match) continue
    const values: Values = {}
    for (const [name, value] of Object.entries(match.groups ?? {})) {
      values[name] =
        among === TEXTS ? translated(value, VALUE_TEXTS, translate) : value
    }
    return translate(key, values)
  }
  return text
}

/** `text` in the user's language, paragraph by paragraph. */
export function trustText(text: string, translate: Translate): string {
  return text
    .split("\n\n")
    .map((paragraph) => translated(paragraph, TEXTS, translate))
    .join("\n\n")
}
