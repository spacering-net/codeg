import { isCustomAgentType } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

import { importantFieldsFor } from "../important-fields"

/**
 * The sections of an agent's detail page, in the one order every layout
 * shows them (DESIGN §8.5): the desktop's detail pane and the phone's detail
 * screen both walk this list. A layout places sections; it never reorders or
 * drops them. Not a schema engine — what a section holds is the page's own
 * JSX, this only says which sections there are, in what order, and for which
 * agents.
 */
export const AGENT_SETTINGS_SECTION_IDS = [
  "overview",
  "accounts",
  "provider",
  "defaults",
  "instructions",
  "tools",
  "trust",
  "advanced",
] as const

export type AgentSettingsSectionId = (typeof AGENT_SETTINGS_SECTION_IDS)[number]

/** What a section's applicability can depend on besides the kind. */
export interface AgentSectionFacts {
  /** The instructions file Codeg edits for this agent, if it has one. */
  instructionsFile?: string | null
}

export interface AgentSettingsSectionDef {
  id: AgentSettingsSectionId
  /** Its title's key, under `AcpAgentSettings`. */
  titleKey: `sections.${AgentSettingsSectionId}`
  /** Starts folded; opening it is the user's call. */
  collapsedByDefault: boolean
  /** What it holds brings its own heading (the Accounts section's
   *  component), so the page adds none. */
  ownHeading?: boolean
  applies: (kind: AgentType, facts?: AgentSectionFacts) => boolean
}

/**
 * Kinds whose settings are their own panel rather than the generic
 * URL / key / model editor (the branches of the page's per-agent JSX).
 */
const OWN_PANEL_KINDS: ReadonlySet<AgentType> = new Set<AgentType>([
  "codex",
  "gemini",
  "open_code",
  "cline",
  "open_claw",
  "hermes",
  "code_buddy",
  "kiro",
  "trae",
  "command_code",
  "minimax_code",
  "kimi_code",
  "pi",
  "cursor",
  "deepseek",
  "qoder",
  "antigravity",
  "grok",
  "zcode",
])

/** Kinds with own panels whose session defaults (models, modes, reasoning,
 *  sandbox) Codeg edits. */
const DEFAULTS_KINDS: ReadonlySet<AgentType> = new Set<AgentType>([
  "claude_code",
  "codex",
  "gemini",
  "cline",
  "open_code",
  "grok",
  "hermes",
  "deepseek",
])

/** The kind is edited by the generic editor (Claude Code included). */
export function usesGenericEditor(kind: AgentType): boolean {
  return !OWN_PANEL_KINDS.has(kind) && !isCustomAgentType(kind)
}

const always = () => true

export const AGENT_SETTINGS_SECTIONS: readonly AgentSettingsSectionDef[] = [
  {
    id: "overview",
    titleKey: "sections.overview",
    collapsedByDefault: false,
    applies: always,
  },
  {
    id: "accounts",
    titleKey: "sections.accounts",
    collapsedByDefault: false,
    ownHeading: true,
    applies: always,
  },
  {
    // Every agent: the ones that can't bind Codeg's model providers say so
    // here (DESIGN §8.6) next to their own sign-in and endpoint.
    id: "provider",
    titleKey: "sections.provider",
    collapsedByDefault: false,
    applies: always,
  },
  {
    id: "defaults",
    titleKey: "sections.defaults",
    collapsedByDefault: false,
    applies: (kind) =>
      DEFAULTS_KINDS.has(kind) ||
      (usesGenericEditor(kind) && importantFieldsFor(kind).model),
  },
  {
    id: "instructions",
    titleKey: "sections.instructions",
    collapsedByDefault: false,
    applies: (_kind, facts) => Boolean(facts?.instructionsFile),
  },
  {
    id: "tools",
    titleKey: "sections.tools",
    collapsedByDefault: false,
    applies: always,
  },
  {
    id: "trust",
    titleKey: "sections.trust",
    collapsedByDefault: false,
    applies: always,
  },
  {
    id: "advanced",
    titleKey: "sections.advanced",
    collapsedByDefault: true,
    applies: always,
  },
]

/** The sections an agent's page shows, in order. */
export function agentSettingsSectionsFor(
  kind: AgentType,
  facts?: AgentSectionFacts
): AgentSettingsSectionDef[] {
  return AGENT_SETTINGS_SECTIONS.filter((section) =>
    section.applies(kind, facts)
  )
}
