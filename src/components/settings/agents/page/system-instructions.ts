// The system instructions section: path split and draft rebase.

import type { AcpAgentInfo } from "@/lib/types"

import type { AgentDraft } from "./agent-draft"

/**
 * Split an instructions file path into its directory (with the trailing
 * separator) and file name, so the panel can elide the directory and keep the
 * name in view. Handles both `/` and `\` separators.
 */
export function splitInstructionsPath(path: string): {
  dir: string
  name: string
} {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))
  return { dir: path.slice(0, cut + 1), name: path.slice(cut + 1) }
}

/**
 * Re-read on refresh: the instructions file is often edited outside codeg (by
 * hand, or by the agent's own CLI), so an untouched editor shows what is on
 * disk now instead of the text it was first loaded with.
 */
export function rebaseSystemInstructionsDraft(
  draft: AgentDraft,
  agent: AcpAgentInfo
): AgentDraft {
  // An unsaved edit is kept as typed; an untouched editor follows the file.
  if (draft.systemInstructionsText !== draft.systemInstructionsBaseline) {
    return draft
  }
  const next = agent.system_instructions_content ?? ""
  if (next === draft.systemInstructionsBaseline) return draft
  return {
    ...draft,
    systemInstructionsText: next,
    systemInstructionsBaseline: next,
  }
}
