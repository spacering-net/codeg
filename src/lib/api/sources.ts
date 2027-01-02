// Calls for `commands::sources`: what each agent can run on (the interface's
// "connections"). New calls go here, not in `@/lib/api`; contract types come
// from `@/lib/agent-contract`.
import {
  parsePickOutcome,
  parseSignInFlow,
  type AccountMode,
  type AgentInstanceId,
  type FoundSource,
  type KindSources,
  type PickOutcome,
  type RemoveImpact,
  type SignInFlow,
  type SourcePolicy,
  type SourceSummary,
} from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"
import type { AgentType, ProviderProtocol } from "@/lib/types"

/**
 * Emitted after a kind's sources, policy, provider or own settings changed;
 * payload `{ kind }`.
 */
export const SOURCES_CHANGED_EVENT = "sources-changed"
/** Emitted after a conversation went to another source, or was set to;
 *  payload `{ conversation_id }`. */
export const CONVERSATION_SOURCE_CHANGED_EVENT = "conversation-source-changed"
/** Emitted after a conversation was stopped by its source, or the stop was
 *  answered; payload `{ conversation_id }`. */
export const CONVERSATION_STOP_CHANGED_EVENT = "conversation-stop-changed"

export interface SourcesChangedPayload {
  kind: AgentType
}

/**
 * Every kind's sources in the agents' order, or only `kind`'s. Only what is
 * already known: never starts a CLI, never uses the network.
 */
export async function listSources(kind?: AgentType): Promise<KindSources[]> {
  const list = await getTransport().call<KindSources[]>("sources_list", {
    kind: kind ?? null,
  })
  return list.map((sources) => ({
    ...sources,
    next: parsePickOutcome(sources.next),
  }))
}

/** What a new conversation in `folderId` would start on now. */
export async function previewSource(
  kind: AgentType,
  folderId?: number | null
): Promise<PickOutcome> {
  const outcome = await getTransport().call<unknown>("source_preview", {
    kind,
    folderId: folderId ?? null,
  })
  return parsePickOutcome(outcome)
}

/** Adds what this computer is already set up with (`KindSources.found`). */
export function addFoundSource(
  kind: AgentType,
  which: FoundSource["which"]
): Promise<SourceSummary> {
  return getTransport().call("source_add_found", { kind, which })
}

export interface AddLoginInput {
  kind: AgentType
  /** Absent or empty: shown by its account. */
  name?: string
  /** Absent: the agent's own folder while that is free, else one of its own.
   *  `same_folder`: the agent's own, refused once something is in it. */
  accountMode?: AccountMode
  /** As typed; never resolved. Absent: a folder Codeg makes. */
  homeDir?: string
  /** The one whose history it shares; absent: the kind's own. */
  shareWith?: AgentInstanceId
  env?: Record<string, string>
}

/**
 * Adds a login and starts signing it in, or joins the sign-in that goes on
 * where it would be. It is in no list until that succeeded, and nothing is
 * left of it otherwise; closing the page ends nothing. The bare kind when
 * nothing at all is set up: the login is then the CLI's own.
 */
export async function addLoginSource(
  input: AddLoginInput
): Promise<{ id: AgentInstanceId; flow: SignInFlow | null }> {
  const { id, flow } = await getTransport().call<{
    id: AgentInstanceId
    flow?: unknown
  }>("source_add_login", { input })
  return { id, flow: parseSignInFlow(flow) }
}

export interface AddKeyInput {
  kind: AgentType
  name?: string
  /** The variables of `AddWays.key`. */
  env: Record<string, string>
}

/** A key of the agent's own vendor. */
export function addKeySource(input: AddKeyInput): Promise<SourceSummary> {
  return getTransport().call("source_add_key", { input })
}

export interface ProviderTarget {
  kind: AgentType
  protocol: ProviderProtocol
  /** In the form the kind's settings edit it. */
  model?: string
}

export interface AddProviderInput {
  providerId: number
  targets: ProviderTarget[]
}

/** Uses a model provider with each of the agents in `targets`. */
export function addProviderSource(
  input: AddProviderInput
): Promise<SourceSummary[]> {
  return getTransport().call("source_add_provider", { input })
}

/** One of the providers a CLI keeps itself (OpenCode, Pi). */
export interface BuiltInProvider {
  id: string
  label: string
  account?: string
}

/** Runs the CLI, so it is asked for only when the user wants to pick one. A
 *  busy computer takes a minute for that (`opencode_credentials.rs`). */
export function listBuiltInProviders(
  kind: AgentType
): Promise<BuiltInProvider[]> {
  return getTransport().call(
    "source_built_in_providers",
    { kind },
    { timeoutMs: 100_000 }
  )
}

export interface AddBuiltInInput {
  kind: AgentType
  nativeProvider: string
  name?: string
}

export function addBuiltInSource(
  input: AddBuiltInInput
): Promise<SourceSummary> {
  return getTransport().call("source_add_built_in", { input })
}

/** An absent field is left as it is; `null` clears one that can be empty. */
export interface SourcePatch {
  /** Empty: shown by what it is. */
  name?: string
  color?: string | null
  enabled?: boolean
  autoUse?: boolean
  /** Replaces them all; a masked value (`••••…`) keeps the stored one. */
  env?: Record<string, string>
  defaultModel?: string | null
  fallbackModel?: string | null
  /** The format it talks to its provider in, and the models it uses there. */
  provider?: { protocol: ProviderProtocol; model: string | null }
}

export function updateSource(
  id: AgentInstanceId,
  patch: SourcePatch
): Promise<SourceSummary> {
  return getTransport().call("source_update", { id, patch })
}

/** Puts `ids` first, in this order; the kind's others follow as they were. */
export function reorderSources(
  kind: AgentType,
  ids: AgentInstanceId[]
): Promise<void> {
  return getTransport().call("sources_reorder", { kind, ids })
}

/** What removing it touches, for the question before it. */
export function getRemoveImpact(id: AgentInstanceId): Promise<RemoveImpact> {
  return getTransport().call("source_remove_impact", { id })
}

/** Removes it; its conversations stay readable. `signOut` also ends its
 *  login, where the impact says it can. `alone` leaves the agent's own
 *  settings, which go with a source of the same account otherwise. */
export function removeSource(
  id: AgentInstanceId,
  signOut = false,
  alone = false
): Promise<void> {
  return getTransport().call("source_remove", { id, signOut, alone })
}

/** Its variables, the credentials among them masked (`••••` and the end). */
export function getSourceEnv(
  id: AgentInstanceId
): Promise<Record<string, string>> {
  return getTransport().call("source_get_env", { id })
}

/** "Repair shared folder": what is in the way is kept aside, and what is
 *  shared linked again. */
export function repairSourceSharing(id: AgentInstanceId): Promise<void> {
  return getTransport().call("source_repair_sharing", { id })
}

export function setSourcePolicy(
  kind: AgentType,
  policy: SourcePolicy
): Promise<void> {
  return getTransport().call("source_policy_set", { kind, policy })
}

/** Stores the key the kind's own settings hold as a model provider, and
 *  answers its id. The source itself doesn't change. */
export function saveSourceAsProvider(kind: AgentType): Promise<number> {
  return getTransport().call("source_save_as_provider", { kind })
}

/** What a terminal on this computer runs an agent on; without any of them, a
 *  login nobody can name. */
export type TerminalSource = Pick<
  SourceSummary,
  "account" | "host" | "key_hint"
>

/** What `changeTerminalSource` would do, or did. */
export interface TerminalChange {
  /** What the terminal uses before it. `null`: nothing, or it can't be told. */
  from: TerminalSource | null
  to: string
  /** The files that would be written, or were. */
  files: string[]
  /** `false`: nothing was changed. */
  done: boolean
}

/**
 * Has the terminal use it too, by writing it into the agent's own settings:
 * once, and only where `can_use_in_terminal` is set. Without `confirm` nothing
 * is changed and the answer says what would be.
 */
export function changeTerminalSource(
  id: AgentInstanceId,
  confirm: boolean
): Promise<TerminalChange> {
  return getTransport().call("source_use_in_terminal", { id, confirm })
}

/**
 * Signs a login out and keeps it: only one with a folder of its own, whose
 * login nothing else uses.
 */
export function signOutSource(id: AgentInstanceId): Promise<void> {
  return getTransport().call("agent_auth_sign_out", { instance: id })
}

/** What an agent ran on before the update that brought sources, and what that
 *  is now, both as they are shown. */
export interface UpgradeNote {
  kind: AgentType
  from: string
  to: string
}

/** The agents the update changed something for, until the user saw it. */
export function listUpgradeNotes(): Promise<UpgradeNote[]> {
  return getTransport().call("source_upgrade_notes")
}

export function upgradeNoteSeen(kind: AgentType): Promise<void> {
  return getTransport().call("source_upgrade_note_seen", { kind })
}
