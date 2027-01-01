import type { AgentType, ProviderProtocol } from "@/lib/types"

import { type Failure, normalizeFailure } from "./failure"
import { isRecord, oneOf } from "./guards"
import type { Timestamp } from "./ids"
import type { AccountMode, AgentInstanceId } from "./instance"
import type { SignInPhase } from "./readiness"

/**
 * What a source (the interface's 「接入方式」) runs on: `own` is the CLI's own
 * settings (the bare kind's, and only its), `login` an account (or the key of
 * an agent that only takes its vendor's), `provider` a model provider of
 * Codeg's list, `built_in` one of the providers the CLI itself keeps.
 */
export type SourceType = "own" | "login" | "provider" | "built_in"

/** A source as lists and menus show it. Of a key, only its last characters. */
export interface SourceSummary {
  id: AgentInstanceId
  source_type: SourceType
  /** The user's name for it; absent = shown by what it is. */
  name?: string
  color?: string
  enabled?: boolean
  /** "Use automatically": picked without the user. */
  auto_use?: boolean
  /** It is what a terminal on this computer uses now. */
  in_terminal?: boolean
  /** The agent's own settings can be made this one (`source_use_in_terminal`). */
  can_use_in_terminal?: boolean
  /** Codeg can sign it out: nothing else runs on its login. */
  can_sign_out?: boolean
  /** The account it is signed in to, when known (an e-mail address). */
  account?: string
  /** The host of its endpoint, when that is not the vendor's. */
  host?: string
  /** The last characters of its key. */
  key_hint?: string
  /** It runs on a key (or an address) rather than on an account signed in to:
   *  the vendor's key of a login, or what the CLI's own settings hold. */
  by_key?: boolean
  /** Its provider has no address in a format the agent can use. */
  no_address?: boolean
  /** Why it can't be used just now, beside its usage and its sign-in. */
  out?: SourceOut
  /** How a login keeps its account; absent for the other types. */
  account_mode?: AccountMode
  /** The folder with its settings, its login and its conversations. */
  folder?: SourceFolder
  /** Its model provider (`provider` only). */
  provider?: SourceProvider
  /** The CLI's id of its provider (`built_in` only). */
  native_provider?: string
  /** The model new sessions start with; absent = the CLI's own. */
  default_model?: string
  /** What a conversation goes on with here when its model is missing. */
  fallback_model?: string
  /** Where the CLI's own settings were found (`own` only). */
  found_in?: FoundIn
  /** Set once deleted: the row stays as a tombstone. */
  removed_at?: Timestamp
}

export interface SourceFolder {
  /** `default`: the agent's own, which a terminal uses too; `made`: by Codeg;
   *  `chosen`: by the user. */
  place: "default" | "made" | "chosen"
  path?: string
  /** `path` with `~` for the home on the computer Codeg runs on. */
  short?: string
}

/** What neither a source's usage report nor its readiness says. */
export type SourceOut = "no_balance" | "service_down"

export interface SourceProvider {
  id: number
  name: string
  /** The preset it was made from: its icon, how it charges by default. */
  preset_id?: string
  /** How it charges, where the user said so. */
  billing?: Billing
  /** The format this source talks to it in (a `ProviderProtocol`). */
  protocol?: string
  /** The models it is used with, as the kind's settings edit them. */
  model?: string
  /** It is used with a key, one too short for a `key_hint` too; an older
   *  server leaves it out. */
  has_key?: boolean
}

/** `metered`: charged by use; `plan`: a subscription. */
export type Billing = "metered" | "plan"

/** Where a CLI's own settings were read from. */
export type FoundIn =
  | { type: "file"; path: string }
  | { type: "variable"; name: string }
  | { type: "unknown" }

/** What a CLI's own settings make it use. */
export type OwnSettings =
  | { type: "nothing" }
  | { type: "login"; account?: string }
  | { type: "key"; host?: string; key_hint?: string; found_in: FoundIn }
  | { type: "unknown" }

/** A kind's sources as its settings and menus show them. */
export interface KindSources {
  kind: AgentType
  policy: SourcePolicy
  /**
   * In the order they are picked in. The kind's own settings are left out
   * while another one is the same account or key (`own_as`).
   */
  sources: SourceSummary[]
  /** The removed ones: what old conversations are shown on. */
  removed?: SourceSummary[]
  /** The listed source that stands for the kind's own settings. */
  own_as?: AgentInstanceId
  /** What a new conversation would start on now. */
  next: PickOutcome
  /** The ones turned on, the one with the most left first, as the rules that
   *  go by that take them; those it isn't known of last. */
  by_left?: AgentInstanceId[]
  /** What this computer is set up with that is not in the list. */
  found?: FoundSource[]
  /** Sign-ins going on, or failed a moment ago, of logins that are in no list
   *  yet. */
  signing_in?: SigningIn[]
  add: AddWays
}

/** A login that is being added. */
export interface SigningIn {
  id: AgentInstanceId
  name?: string
  phase: SignInPhase
  /** `SignInFlow.id`. */
  flow: number
  /** It uses the browser of the computer Codeg runs on, and another one that
   *  does ends it. */
  in_browser_here?: boolean
}

export interface FoundSource {
  /** `own`: what the CLI's settings make it use; `login`: one beside it;
   *  `key`: one only the user's login shell exports, beside it too. */
  which: "own" | "login" | "key"
  account?: string
  host?: string
  key_hint?: string
  found_in?: FoundIn
}

/** How a source can be added to a kind. */
export interface AddWays {
  /** How another login can be kept; absent: only one. */
  account_modes?: AccountMode[]
  /** The kind has a login at all. */
  login?: boolean
  /** Codeg can tell whether it is signed in. */
  tells_sign_in?: boolean
  /** The provider formats it can talk; absent: no model provider. */
  protocols?: ProviderProtocol[]
  /** It takes a key of its vendor's. */
  key?: KeyForm
  /** The agent's own folder, for a login. */
  default_folder?: DefaultFolder
}

/** The agent's own folder as somewhere to sign in to. */
export interface DefaultFolder {
  path?: string
  short?: string
  /** Why no login goes there; absent: one can. */
  taken?: FolderTaken
}

/** `something`: a key in its sign-in files, or what can't be read;
 *  `other_provider`: the agent would go on using that. */
export type FolderTaken =
  | { type: "login"; account?: string }
  | { type: "something" }
  | { type: "signing_in" }
  | { type: "other_provider" }
  | { type: "unknown" }

/** The variables a vendor's key and what goes with it are passed in. */
export interface KeyForm {
  env: string
  extra?: string[]
}

/** What removing a source touches. */
export interface RemoveImpact {
  /** Conversations on it; they stay readable. */
  conversations: number
  /** What is fixed to it, by name; goes back to picking by the rules. */
  fixed?: string[]
  /** The kind's last one. */
  last?: boolean
  /** Others in its folder or sharing its history. */
  shared_by?: AgentInstanceId[]
  can_sign_out?: boolean
}

/** How a kind's sources are picked: the three questions of its settings. */
export interface SourcePolicy {
  new_session: NewSessionRule
  when_out: WhenOut
  once_back: OnceBack
  background: BackgroundRule
  /** Percent of an allowance background work leaves to the user. */
  keep_for_me?: number
}

export const NEW_SESSION_RULES = [
  "in_order",
  "last_used",
  "most_left",
  "soonest_reset",
  "take_turns",
] as const
export type NewSessionRule = (typeof NEW_SESSION_RULES)[number]

export const WHEN_OUT_RULES = [
  "ask",
  "switch_in_order",
  "switch_most_left",
  "wait_for_reset",
  "stop",
] as const
export type WhenOut = (typeof WHEN_OUT_RULES)[number]

export type OnceBack = "stay" | "go_back"

export type BackgroundRule =
  | { type: "as_new_sessions" }
  | { type: "as_parent" }
  | { type: "fixed"; instance: AgentInstanceId }

export const DEFAULT_SOURCE_POLICY: SourcePolicy = {
  new_session: "in_order",
  when_out: "ask",
  once_back: "stay",
  background: { type: "as_new_sessions" },
}

/** What the picker answers. Open: an unknown `type` reads as `"unknown"`. */
export type PickOutcome =
  | {
      type: "picked"
      instance: AgentInstanceId
      /** The model to go on with; absent = the source's default. */
      model?: string
      reason: PickReason
    }
  /** Sources could be used, but none may be used without the user. */
  | { type: "ask_user"; candidates: AgentInstanceId[] }
  | { type: "no_source"; why: NoSource }
  | { type: "unknown" }

export const PICK_OUTCOME_TYPES = [
  "picked",
  "ask_user",
  "no_source",
  "unknown",
] as const satisfies readonly PickOutcome["type"][]

/** Why a conversation is on its source. Open: reads as `"unknown"`. */
export type PickReason =
  | { type: "by_hand" }
  | { type: "fixed" }
  | { type: "only" }
  | { type: "rule"; rule: NewSessionRule }
  | { type: "as_parent" }
  | { type: "switched"; from: AgentInstanceId; because: OutReason }
  | { type: "went_back"; from: AgentInstanceId }
  | { type: "unknown" }

export const PICK_REASON_TYPES = [
  "by_hand",
  "fixed",
  "only",
  "rule",
  "as_parent",
  "switched",
  "went_back",
  "unknown",
] as const satisfies readonly PickReason["type"][]

/** Why there is nothing to pick. Open: reads as `"other"`. */
export type NoSource =
  | { type: "not_set_up" }
  | { type: "all_off" }
  | { type: "not_in_this_folder" }
  | { type: "sign_in_needed" }
  /** `instance` is the one that is back first, `earliest` when. */
  | { type: "all_out"; instance?: AgentInstanceId; earliest?: Timestamp }
  | { type: "no_model"; model?: string }
  /** The one that stopped is the only one. */
  | { type: "no_other" }
  /** The one it is fixed to can't be used. */
  | { type: "fixed"; instance: AgentInstanceId; because: OutReason }
  | { type: "other" }

export const NO_SOURCE_TYPES = [
  "not_set_up",
  "all_off",
  "not_in_this_folder",
  "sign_in_needed",
  "all_out",
  "no_model",
  "no_other",
  "fixed",
  "other",
] as const satisfies readonly NoSource["type"][]

/** Why a source is out. Open: an unknown one reads as `"other"`. */
export const OUT_REASONS = [
  "usage_limit",
  "no_balance",
  "signed_out",
  "key_refused",
  "service_down",
  "removed",
  "turned_off",
  "not_in_this_folder",
  "other",
] as const
export type OutReason = (typeof OUT_REASONS)[number]

/**
 * `asking`: the card asks; `waiting`: goes on by itself at `until`; `taken`:
 * someone is acting on it.
 */
export type StopPhase = "asking" | "waiting" | "taken"

/** What a stopped conversation belongs to. */
export type StopOwner =
  | { type: "automation_run"; run_id: number; next_at?: Timestamp }
  | { type: "work_task"; task_id: number }
  | { type: "delegation"; parent: number }
  | { type: "unknown" }

/** A conversation stopped by its source, as the card shows it. */
export interface ConversationStop {
  conversation_id: number
  /** The attempt that stopped; an answer names it. */
  attempt_id: string
  instance: AgentInstanceId
  reason: OutReason
  until?: Timestamp
  phase: StopPhase
  /** What was answered, while it is `taken`. */
  answer?: StopAction
  /** What the agent said as it stopped. */
  failure?: Failure
  /** Why the last answer didn't work; it asks again. */
  error?: string
  owner?: StopOwner
  /** What to go on with, best first. */
  offers?: StopOffer[]
  /** Background work still running, which a switch waits for. */
  running_tasks?: string[]
}

export interface StopOffer {
  instance: AgentInstanceId
  carried: Carried
  /** As in `SwitchOption.why`. */
  why?: HandoffReason
  /** As in `SwitchOption.can_keep_all`. */
  can_keep_all?: boolean
  /** The model it goes on with, when that is another one. */
  model?: string
  /** Other conversations stopped on the same source that could go on with it
   *  too, while it asks. */
  others?: StopRef[]
}

export interface StopRef {
  conversation_id: number
  attempt_id: string
}

export type StopAction =
  | {
      type: "switch"
      to: AgentInstanceId
      model?: string
      /** Stop the background work instead of waiting for it. */
      stop_background_work?: boolean
      /** Copy the whole conversation there, where that can be done. */
      keep_all?: boolean
      /** What another agent starts with. */
      start?: SwitchStart
    }
  | { type: "wait" }
  | { type: "retry" }
  | { type: "cancel" }

export interface StopAnswered {
  conversation_id: number
  /** `false`: it had been answered, or went on, meanwhile. */
  done: boolean
  error?: string
}

/**
 * How much of a conversation another source goes on with: the agent's own
 * session (`native`), a new one told the latest of it (`recent`), or the
 * agent's own earlier session, told what happened since (`since_then`).
 */
export type Carried = "native" | "recent" | "since_then"

/**
 * Why a conversation doesn't go on in the session it is in: the agent opens that
 * only on the provider it was started with (`provider_mismatch`), the other source
 * couldn't read it or one like it (`refused`) or keeps its own in another folder
 * (`other_folder`), another conversation has it there (`session_taken`), it can't be
 * opened again (`history_unreadable`), it is another agent's (`other_agent`), or one
 * the conversation left holds more (`holds_less`). Open: more may come.
 */
export type HandoffReason =
  | "provider_mismatch"
  | "refused"
  | "other_folder"
  | "session_taken"
  | "history_unreadable"
  | "other_agent"
  | "holds_less"
  | "other"

/** One row of a conversation's source menu. */
export interface SwitchOption {
  instance: AgentInstanceId
  /** How it would go on; absent when it can't be picked. */
  carried?: Carried
  /** Why only the latest would go along (`recent`). */
  why?: HandoffReason
  /** It keeps its sessions in another folder, and the conversation can be
   *  copied there whole: then it goes on in the session it has. */
  can_keep_all?: boolean
  /** The model it would go on with, when that is another one. */
  model?: string
  /** It has the conversation's model. */
  same_model?: boolean
  /** Why it can't be picked, or can't be used right now. */
  blocked?: OutReason
  until?: Timestamp
}

/** What a conversation runs on, for the menu beside the model menu. */
export interface ConversationSource {
  conversation_id: number
  instance: AgentInstanceId
  /** Picked for the next message. */
  next?: NextPick
  /** Why it is on the one it is on, when known. */
  reason?: PickReason
  /** The user doesn't want it switched automatically. */
  stays?: boolean
  /**
   * Why it can't go on where it is, until the user picks another one or turns
   * this one on again: `removed`, `turned_off`, `not_in_this_folder`.
   */
  gone?: OutReason
  /** What it last ran with, on `instance`; absent when that was never
   *  recorded. */
  settings?: ConversationSettings
  /**
   * A message went out to this other agent, picked for it, and nobody knows
   * whether it arrived: nothing goes on until the user says which of the two
   * does.
   */
  unsettled?: AgentInstanceId
}

/** What came of the user's word on an `unsettled` message. */
export interface AgentSwitchSettled {
  source: ConversationSource
  /** The message, for the one request that took it back: by the id it was sent
   *  under, in the user's own words. */
  message?: SettledMessage | null
}

export interface SettledMessage {
  id: string
  text: string
}

/** The settings a conversation last ran with and goes on with, known before
 *  its session is up. */
export interface ConversationSettings {
  mode?: string
  /** Picked for the next message. */
  next_mode?: string
  /** By option id: a choice's value, `"true"` or `"false"` for a switch. */
  options?: Record<string, string>
}

/** A source picked for the next message. */
export interface NextPick {
  instance: AgentInstanceId
  model?: string
  /** The whole conversation is copied there. */
  keep_all?: boolean
  /** What another agent starts with. */
  start?: SwitchStart
}

/** What a conversation starts with on another agent, beside the model. */
export interface SwitchStart {
  /** The mode the user set for this switch; absent: the one that lets the
   *  agent do no more without asking than the one before. */
  mode?: string
  /** The user agreed that nobody knows what the agent does without asking, or
   *  that it always does more than the one before. */
  unlisted_ok?: boolean
  /** By option id, as in `ConversationSettings`. */
  options?: Record<string, string>
}

/** The other agents a conversation can go on with. */
export interface AgentSwitchOptions {
  /** Why it stays with its agent; there are no `agents` then. */
  refused?: CannotSwitch
  /** Every other agent that is turned on, in the order of the agents list. */
  agents?: AgentOption[]
}

/** Why a conversation stays with its agent: a subagent's goes with its parent,
 *  an assistant's with its profile. */
export type CannotSwitch = "sub_agent" | "assistant" | "other"

/** How a conversation would go on with another agent. */
export interface AgentOption {
  agent: AgentType
  /** The source it would go on with; absent when the agent has none that can be
   *  used now. */
  instance?: AgentInstanceId
  /** How much of the conversation goes along. */
  carried?: Carried
  /** What it would start with: what the conversation last had there, and the
   *  mode that goes with the permissions it has now. */
  start?: SwitchStart
  model?: string
  /** No mode of the agent is known to do no more without asking than the one
   *  before: the user picks one, or agrees (`SwitchStart.unlisted_ok`). */
  asks_mode?: boolean
}

/** When a pick in a conversation takes effect. */
export type SwitchWhen = "now" | "next_message"

export function parsePickReason(value: unknown): PickReason {
  if (!isRecord(value)) return { type: "unknown" }
  const type = oneOf(value.type, PICK_REASON_TYPES, "unknown")
  if (type === "unknown") return { type }
  if (type === "switched") {
    return {
      type,
      from: value.from as AgentInstanceId,
      because: oneOf(value.because, OUT_REASONS, "other"),
    }
  }
  return value as unknown as PickReason
}

export function parsePickOutcome(value: unknown): PickOutcome {
  if (!isRecord(value)) return { type: "unknown" }
  const type = oneOf(value.type, PICK_OUTCOME_TYPES, "unknown")
  if (type === "unknown") return { type }
  const outcome = value as unknown as PickOutcome
  if (outcome.type === "picked") {
    return { ...outcome, reason: parsePickReason(outcome.reason) }
  }
  if (outcome.type === "no_source") {
    const { why } = outcome
    if (oneOf(why?.type, NO_SOURCE_TYPES, "other") === "other") {
      return { type: "no_source", why: { type: "other" } }
    }
    if (why.type === "fixed") {
      const because = oneOf(why.because, OUT_REASONS, "other")
      return { type: "no_source", why: { ...why, because } }
    }
  }
  return outcome
}

/** With its open values normalized; `null` when `value` isn't one. */
export function parseConversationSource(
  value: unknown
): ConversationSource | null {
  if (!isRecord(value) || typeof value.instance !== "string") return null
  const source = value as unknown as ConversationSource
  return {
    ...source,
    ...(source.reason ? { reason: parsePickReason(source.reason) } : {}),
    ...(source.gone ? { gone: oneOf(source.gone, OUT_REASONS, "other") } : {}),
  }
}

/** A stop with its open values normalized; `null` when `value` isn't one. */
export function parseConversationStop(value: unknown): ConversationStop | null {
  if (!isRecord(value) || typeof value.attempt_id !== "string") return null
  const stop = value as unknown as ConversationStop
  return {
    ...stop,
    reason: oneOf(stop.reason, OUT_REASONS, "other"),
    ...(stop.failure ? { failure: normalizeFailure(stop.failure) } : {}),
  }
}
