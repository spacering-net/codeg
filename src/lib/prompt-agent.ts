import { knownAgentSkills, useAgentSkills } from "@/hooks/use-agent-skills"
import { getLastAdvertisedCommands } from "@/lib/advertised-commands-store"
import { respellInvocations } from "@/lib/invocation-token"
import type { AgentType, PromptDraft, PromptHandle } from "@/lib/types"
import type { PromptOwner } from "@/lib/waiting-prompts"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  composerAgentOf,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"

/** A message that waited, as it was written. */
interface WrittenPrompt {
  draft: PromptDraft
  modeId: string | null
  /** The agent it was written for; absent where nobody could say. */
  agent?: AgentType
  /** The backend has what is sent; `draft` only shows it. */
  promptHandle?: PromptHandle
}

/** What an agent is known to offer in a folder. */
interface Offered {
  agent: AgentType
  /** What it said it takes, as it is called. Only of Codex's `$deploy` does
   *  that say that it is a skill. */
  commands: ReadonlySet<string>
  /** Its skills, by name. */
  skills: ReadonlySet<string>
}

/** How some agents call a skill, as `/deploy` could be a command of theirs. */
const SKILL_CALL = "/skill:"

function folderOf(id: number): string | null {
  const { conversations, getFolder } = useAppWorkspaceStore.getState()
  const row = conversations.find((one) => one.id === id)
  return (row && getFolder(row.folder_id)?.path) ?? null
}

function offeredIn(folder: string | null, agent: AgentType): Offered {
  const commands = new Set<string>()
  const skills = new Set(knownAgentSkills(agent, folder).map(({ id }) => id))
  for (const { name } of getLastAdvertisedCommands(agent, folder) ?? []) {
    const isSkill = name.startsWith("$")
    commands.add(isSkill ? name : `/${name}`)
    if (isSkill) skills.add(name.slice(1))
  }
  return { agent, commands, skills }
}

/** The name of what `token` calls at the agent it was written for, as far as
 *  that may be a skill; `null` for a word, or a command that is none. */
function skillCalled(token: string, at: Offered): string | null {
  const name = token.slice(1)
  if (at.agent === "codex") {
    return token.startsWith("$") && at.skills.has(name) ? name : null
  }
  if (token.startsWith("$")) return null
  if (token.startsWith(SKILL_CALL)) {
    const skill = token.slice(SKILL_CALL.length)
    return at.commands.has(token) || at.skills.has(skill) ? skill : null
  }
  // Its skill of that name is called otherwise.
  if (at.commands.has(SKILL_CALL + name)) return null
  return at.commands.has(token) || at.skills.has(name) ? name : null
}

/** How an agent calls its skill `name`; `null` when it has none, or never said
 *  so. */
function callOf(name: string, at: Offered): string | null {
  if (!at.skills.has(name)) return null
  if (at.agent === "codex") return `$${name}`
  const calls = [SKILL_CALL + name, `/${name}`]
  return calls.find((call) => at.commands.has(call)) ?? null
}

/** `draft`, written for the agent `from`, for `to`: only what called something
 *  at the one is called anew, and only when it is a skill at the other. A word
 *  that merely looks like it stays a word, and no skill becomes a command. */
function respelled(
  draft: PromptDraft,
  folder: string | null,
  { from, to }: { from: AgentType; to: AgentType }
): PromptDraft {
  const before = offeredIn(folder, from)
  const now = offeredIn(folder, to)
  const spell = (token: string) => {
    const name = skillCalled(token, before)
    if (name === null) return token
    // A command that Codex has as well is that one's.
    const isSkill = before.skills.has(name)
    if (to === "codex" && !isSkill && now.commands.has(token)) return token
    return callOf(name, now) ?? token
  }
  return {
    blocks: draft.blocks.map((block) =>
      block.type === "text"
        ? { ...block, text: respellInvocations(block.text, spell) }
        : block
    ),
    displayText: respellInvocations(draft.displayText, spell),
  }
}

/**
 * `prompt` as it goes to the agent `owner`'s next message goes to. One written
 * for another agent leaves out its mode, which is that other agent's, for the
 * one in force, and calls a skill the way this one reads it.
 */
export function fitToAgent<P extends WrittenPrompt>(
  owner: PromptOwner,
  prompt: P
): P {
  if (typeof owner !== "number" || !prompt.agent) return prompt
  const agent = composerAgentOf(owner)
  if (agent === null || agent === prompt.agent) return prompt
  return {
    ...prompt,
    agent,
    modeId: null,
    draft: prompt.promptHandle
      ? prompt.draft
      : respelled(prompt.draft, folderOf(owner), {
          from: prompt.agent,
          to: agent,
        }),
  }
}

/** Has read what `fitToAgent` goes by when one of `prompts`, written for
 *  another agent, is sent: the skills of the one it goes to. */
export function useSkillsToFit(
  owner: PromptOwner | null,
  prompts: readonly Pick<WrittenPrompt, "agent">[]
): void {
  const id = typeof owner === "number" ? owner : null
  const agent = useConversationSourceStore(() =>
    id === null ? null : composerAgentOf(id)
  )
  const folder = useAppWorkspaceStore(() => (id === null ? null : folderOf(id)))
  const waits = prompts.some((one) => one.agent && one.agent !== agent)
  useAgentSkills(waits ? agent : null, folder)
}
