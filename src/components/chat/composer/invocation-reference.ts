import type { KnownInvocations } from "@/lib/invocation-token"
import {
  isCustomAgentType,
  type AgentSkillItem,
  type AgentType,
  type AvailableCommandInfo,
} from "@/lib/types"

import type { ReferenceAttrs } from "./types"

/**
 * Builders that turn a runtime command / skill into the inline `reference`
 * badge the composer embeds (refType `skill`). They carry no `uri`, so on send
 * `referenceToMarkdown` serializes them to their literal invocation token
 * `${prefix}${id}` — `/command`, `$skill` — exactly the text the agent CLI
 * executes. `meta.invocationPrefix` drives that prefix; `meta.scope === "expert"`
 * (set elsewhere) is kept for the editor's leading-badge replace logic.
 */

export type InvocationPrefix = "/" | "$"

/**
 * The trigger under which the composer menus list an agent's skills read from
 * disk (`useAgentSkills`), or `null` when the agent advertises its skills as
 * commands itself, so they already reach the `/` menu through
 * `availableCommands`.
 *
 * - Codex: `$`, its own skill-mention syntax. Its `$` menu is the disk list.
 * - Antigravity: `/`, beside its commands. The retired standalone server
 *   advertised only its built-ins (`/plan`, `/logout`, `/usage`), never a
 *   skill. `agy acp` advertises the skills it loads as commands too, so once
 *   connected each disk skill is dropped as a duplicate of its command, and
 *   before that (no connection yet) the disk list fills the `/` menu. A
 *   `/<skill>` the user sends reaches the model as written.
 * - OpenCode: `/`, the same way. 1.x turned every skill into a command; 2.x
 *   through 2.4.2 advertised only its commands (`/init`, `/review`, `/goal`,
 *   `/compact`, plus configured and MCP-prompt ones) and left a `/<skill>` to
 *   the model, which loads it with its `skill` tool. 2.4.3 advertises each
 *   skill it loads as a command too, so once connected each disk skill is
 *   dropped as a duplicate of its command, and a `/<skill>` the user sends
 *   reaches the model as written with that skill's content attached.
 * - Custom ACP agents (`custom:<id>`): `/`. codeg cannot tell whether an
 *   arbitrary ACP server advertises its skills (Antigravity's
 *   `agy_acp_server` run as a custom agent never does), so the scan follows the
 *   user's own declaration instead: a custom agent that declares a dedicated
 *   skills directory or the shared `.agents/skills` store lists those skills,
 *   and one that declares neither gets `supported: false` and an empty list. A
 *   declared skill the agent also advertises as a command is dropped by
 *   {@link skillsForMenu}, so it is not listed twice.
 */
export function diskSkillTrigger(
  agentType: AgentType | null | undefined
): InvocationPrefix | null {
  if (!agentType) return null
  if (agentType === "codex") return "$"
  if (
    agentType === "antigravity" ||
    agentType === "open_code" ||
    isCustomAgentType(agentType)
  ) {
    return "/"
  }
  return null
}

/**
 * The trigger a composer's menu lists disk skills under: the agent's own
 * ({@link diskSkillTrigger}), or `fallback` when the agent names none.
 *
 * The fallback is for a composer with no live session behind it — the
 * assistant's box. Nothing there advertises the agent's skills as commands, so
 * an agent that normally does (Claude, Kimi) answers null from
 * {@link diskSkillTrigger}, and the skills read from disk would have no trigger
 * at all. The owner still invokes such a skill by typing its name, so the box
 * lists them under the host's trigger.
 *
 * An agent's own trigger always wins: Codex's skills are its `$` syntax, and
 * listing them under `/` would insert a token it does not run. Without an agent
 * there is nothing to invoke either, so the fallback never stands in for one.
 */
export function skillTriggerFor(
  agentType: AgentType | null | undefined,
  fallback?: InvocationPrefix | null
): InvocationPrefix | null {
  if (!agentType) return null
  return diskSkillTrigger(agentType) ?? fallback ?? null
}

/**
 * The disk skills a menu offers under `trigger`. Under `/` they share the menu
 * with the agent's own commands, and a skill whose `/<id>` is also a command is
 * left out: sending that token runs the command, so the skill row could not do
 * what it says. Antigravity, for one, intercepts `/plan`, `/logout` and
 * `/usage` before its model sees them, and OpenCode runs any advertised
 * command, `/review` included.
 */
export function skillsForMenu(
  skills: readonly AgentSkillItem[],
  commands: readonly Pick<AvailableCommandInfo, "name">[],
  trigger: InvocationPrefix
): readonly AgentSkillItem[] {
  if (trigger !== "/" || commands.length === 0) return skills
  const commandTokens = new Set(
    commands.map((cmd) => commandInvocationToken(cmd.name))
  )
  return skills.filter((skill) => !commandTokens.has(`/${skill.id}`))
}

/**
 * The literal token an advertised command executes as. Codex (via codex-acp)
 * advertises its skills as commands NAMED `$<skill>` — for those the `$` IS the
 * invocation prefix (`$deploy`), not part of the name, so no `/` is prepended.
 * Every other command runs as `/<name>`. Menus render this token so the row
 * matches exactly what will be sent.
 */
export function commandInvocationToken(name: string): string {
  return name.startsWith("$") ? name : `/${name}`
}

const NO_SKILL_COMMANDS: ReadonlySet<string> = new Set()

/**
 * The names of the advertised commands a `/` menu shows as skills, or an empty
 * set when it should show none.
 *
 * claude-agent-acp (0.99.1+) marks a command as a skill in two passes. The
 * list `session/new` sends marks only the skills whose `SKILL.md` the adapter
 * found itself, under the cwd or the home directory. Once Claude Code's own
 * skill list has been read (shortly after the session's first prompt starts),
 * it sends the list again with every skill marked, the plugin and nested ones
 * with their path and the ones bundled with the CLI (`simplify`, `loop`, …)
 * with the kind alone. A list made before that read would show some skills
 * marked and others not, so the marks count only in a list that has a skill
 * without a path: only that read produces one. Until then (and in a list from
 * a session that never prompts, such as the agent-options probe) every row
 * keeps the one look it has always had.
 */
export function skillMarkedCommands(
  commands: readonly Pick<
    AvailableCommandInfo,
    "name" | "skill" | "skill_path"
  >[]
): ReadonlySet<string> {
  if (!commands.some((cmd) => cmd.skill && !cmd.skill_path)) {
    return NO_SKILL_COMMANDS
  }
  return new Set(commands.filter((cmd) => cmd.skill).map((cmd) => cmd.name))
}

/**
 * What the agent says goes after a command (codex `/review-branch` → `branch
 * name`, claude `/mcp` → `[reconnect|enable|disable [<server>|all]]`), or
 * `null` when it advertises nothing to type there. Menus show it beside the
 * token; selecting the command still inserts the token alone.
 */
export function commandInputHint(cmd: AvailableCommandInfo): string | null {
  return cmd.input_hint?.trim() || null
}

/** A `/`-triggered ACP slash command → command badge (`/name` — except a
 *  Codex skill-as-command named `$skill`, whose `$` moves into the prefix so it
 *  serializes to `$skill`, the token Codex actually executes). */
export function commandToReference(cmd: AvailableCommandInfo): ReferenceAttrs {
  const isCodexSkill = cmd.name.startsWith("$")
  const id = isCodexSkill ? cmd.name.slice(1) : cmd.name
  return {
    refType: "skill",
    id,
    label: id,
    uri: null,
    meta: { invocationPrefix: isCodexSkill ? "$" : "/" },
  }
}

/** A `/`- or `$`-triggered agent skill → skill badge (`${prefix}${id}`). */
export function skillToReference(
  skill: AgentSkillItem,
  prefix: InvocationPrefix
): ReferenceAttrs {
  return {
    refType: "skill",
    id: skill.id,
    label: skill.name || skill.id,
    uri: null,
    meta: { invocationPrefix: prefix, scope: skill.scope },
  }
}

/**
 * The {@link KnownInvocations} of a composer: exactly the tokens its own
 * `/`·`$` menu can offer, written the way they are sent — so whatever the menu
 * would insert as a badge is also what typed or pasted text is allowed to become
 * one, and nothing else is.
 *
 * `skills` are the on-disk skills the menu lists for an agent that does not
 * advertise them itself (see {@link diskSkillTrigger}), keyed with the prefix
 * that agent triggers them by.
 */
export function buildKnownInvocations(
  commands: readonly Pick<AvailableCommandInfo, "name">[] | null | undefined,
  skills?: readonly AgentSkillItem[] | null,
  skillPrefix: InvocationPrefix = "/"
): KnownInvocations {
  const tokens = new Set<string>()
  for (const cmd of commands ?? []) {
    if (cmd.name) tokens.add(commandInvocationToken(cmd.name))
  }
  for (const skill of skills ?? []) {
    if (skill.id) tokens.add(`${skillPrefix}${skill.id}`)
  }
  return tokens
}
