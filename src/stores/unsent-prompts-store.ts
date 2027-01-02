import { create } from "zustand"

import type { QueuedMessage } from "@/hooks/use-message-queue"
import type { ItemId, TurnId } from "@/lib/agent-contract"
import { isAgentDelivery } from "@/lib/agent-messages"
import { acpPromptsSent } from "@/lib/api"
import { asDeliveryUnknownError, isAnswerLost } from "@/lib/prompt-delivery"
import {
  isCustomAgentType,
  type AgentType,
  type PromptDelivery,
  type PromptDraft,
} from "@/lib/types"
import {
  forgetWaitingPrompts,
  isOnRecord,
  saveWaitingPrompts,
  takeLeftPrompts,
  type PromptOwner,
  type UnsentDelivery,
  type UnsentPrompt,
} from "@/lib/waiting-prompts"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime-store"
import { agentOf, sessionsOf } from "@/stores/conversation-runtime/transcript"
import { composerAgentOf } from "@/stores/conversation-source-store"

export type { UnsentDelivery, UnsentPrompt } from "@/lib/waiting-prompts"

// The messages waiting to reach the agent, by conversation (or by draft tab,
// for a chat that has none yet): the ones queued to go when it is free, the
// ones on their way, and the ones that didn't go through, which the composer
// lists as "Not sent" until the user sends them again or drops them. Nothing
// here sends anything.
//
// All are stored as they change (`waiting-prompts.ts`). What a page that is
// gone left there comes back as "Not sent", never into the queue: by now the
// message may no longer fit. The backend is asked about one that was on its
// way (`askAboutPrompt`).

/** A message handed to the backend, watched until its turn went well. */
export interface SentPrompt {
  opId: string
  draft: PromptDraft
  modeId: string | null
  /** See `UnsentPrompt.agent`. */
  agent?: AgentType
  /** See `UnsentPrompt.held`. */
  held?: boolean
  /** See `UnsentPrompt.sentAt`. */
  sentAt?: number
  /** It hasn't gone to the backend yet: the conversation is being created, or
   *  a setting made first. */
  starting?: boolean
  /** Should the page go now, something else brings it back: an edited message
   *  (`sent-edits.ts`), or one that goes on with a cut-off turn, which is
   *  offered again. */
  unstored?: boolean
  /** The server has said nothing for a while. */
  silent?: boolean
  /** The backend said that it went out. */
  admitted?: boolean
  /** The connection whose transcript was shown when it went, and the last
   *  user message in it. */
  connectionId?: string | null
  afterMessage?: string | null
  /** The conversation's latest turn when it went: only a later one can be
   *  the turn it started. */
  afterTurn: TurnId | null
  /** Ends the send, which otherwise repeats until it is answered. */
  sending?: AbortController
}

type ByOwner<V> = Readonly<Record<PromptOwner, V>>

interface UnsentPromptsStore {
  unsent: ByOwner<readonly UnsentPrompt[]>
  sent: ByOwner<readonly SentPrompt[]>
  /** The queue, live (`useMessageQueue`). */
  queued: ByOwner<QueuedMessage[]>
  /** The queued row being edited, as it was: it may go out before the edit is
   *  saved. */
  editing: ByOwner<QueuedMessage>
}

export const useUnsentPromptsStore = create<UnsentPromptsStore>(() => ({
  unsent: {},
  sent: {},
  queued: {},
  editing: {},
}))

// A send ends with its message's place among the ones on their way, whatever
// took it from there: it would go out again under an id that is settled.
useUnsentPromptsStore.subscribe((next, previous) => {
  if (next.sent === previous.sent) return
  const going = new Set(allSends(next))
  for (const sending of allSends(previous)) {
    if (!going.has(sending)) sending?.abort()
  }
})

function allSends({ sent }: UnsentPromptsStore) {
  return Object.values(sent).flatMap((prompts: readonly SentPrompt[]) =>
    prompts.map((prompt) => prompt.sending)
  )
}

const NO_UNSENT: readonly UnsentPrompt[] = []
const NO_SENT: readonly SentPrompt[] = []
const NO_QUEUED: QueuedMessage[] = []

export function selectUnsent(
  state: UnsentPromptsStore,
  owner: PromptOwner | null
): readonly UnsentPrompt[] {
  if (owner === null) return NO_UNSENT
  return state.unsent[owner] ?? NO_UNSENT
}

export function selectSent(
  state: UnsentPromptsStore,
  owner: PromptOwner | null
): readonly SentPrompt[] {
  if (owner === null) return NO_SENT
  return state.sent[owner] ?? NO_SENT
}

export function selectQueued(
  state: UnsentPromptsStore,
  owner: PromptOwner
): QueuedMessage[] {
  return state.queued[owner] ?? NO_QUEUED
}

/** Whether `owner` has messages waiting, queued or not sent. */
export function hasWaitingPrompts(owner: PromptOwner): boolean {
  const state = useUnsentPromptsStore.getState()
  return (
    selectQueued(state, owner).length > 0 ||
    selectUnsent(state, owner).length > 0
  )
}

/** Whether a message of `owner`'s is out without an answer: what is written
 *  meanwhile goes behind it. */
export function hasUnansweredPrompt(owner: PromptOwner): boolean {
  return selectSent(useUnsentPromptsStore.getState(), owner).some(
    (prompt) => prompt.sentAt !== undefined && !prompt.admitted
  )
}

/** Whether `prompt` is still on its way, as far as anybody has said. */
function isUnanswered(
  prompt: Pick<SentPrompt, "admitted" | "sentAt" | "starting">
): boolean {
  return !prompt.admitted && (prompt.starting === true || isOnRecord(prompt))
}

function withValue<V>(
  all: ByOwner<V>,
  owner: PromptOwner,
  value: V | null
): ByOwner<V> {
  const next = { ...all }
  if (value !== null) next[owner] = value
  else delete next[owner]
  return next
}

function withList<L extends readonly unknown[]>(
  all: ByOwner<L>,
  owner: PromptOwner,
  list: L
): ByOwner<L> {
  return withValue(all, owner, list.length > 0 ? list : null)
}

/** Conversations whose last tab closed: what still comes back for them, a
 *  message the agent turned out to be busy for, joins the "Not sent" ones. */
const setAside = new Set<PromptOwner>()

/** Conversations that are gone: what still comes back for them is dropped. */
const deleted = new Set<PromptOwner>()

/** A queued message as the "not sent" list shows it. */
function asUnsent(item: QueuedMessage): UnsentPrompt {
  // On its way into the running turn it is known by its row alone.
  const before = item.steering ? undefined : item.sent
  return {
    opId: item.id,
    draft: item.draft,
    modeId: item.modeId,
    delivery: item.steering || before ? "unconfirmed" : "not_sent",
    reason: null,
    ...(item.agent ? { agent: item.agent } : {}),
    ...(item.promptHandle ? { held: true } : {}),
    ...(before ? { ...before, asking: true } : {}),
  }
}

/** A message on its way as a page that takes it over finds it. One that went
 *  to a backend nobody can ask leaves nothing: it usually arrived. */
function leftOnItsWay(sent: SentPrompt): UnsentPrompt[] {
  const { opId, draft, modeId, agent, held, sentAt } = sent
  if (sent.unstored || (!sent.starting && sentAt === undefined)) return []
  return [
    {
      opId,
      draft,
      modeId,
      agent,
      held,
      sentAt,
      delivery: sentAt === undefined ? "not_sent" : "unconfirmed",
      reason: null,
    },
  ]
}

/** Stores what waits for `owner`. False when it didn't all fit. */
function keep(owner: PromptOwner): boolean {
  const state = useUnsentPromptsStore.getState()
  // One that came back from its way is stored as what it is now.
  const rows = new Map<string, UnsentPrompt>()
  for (const row of [
    ...selectSent(state, owner).flatMap(leftOnItsWay),
    ...selectUnsent(state, owner),
    ...selectQueued(state, owner).map(asUnsent),
  ]) {
    rows.set(row.opId, { ...row, asking: undefined })
  }
  return saveWaitingPrompts(owner, [...rows.values()])
}

/** `prompt` with the agent it is written for: the one its conversation's
 *  composer is on now, unless it says so itself. */
export function writtenNow<P extends { agent?: AgentType }>(
  owner: PromptOwner,
  prompt: P
): P {
  if (prompt.agent || typeof owner !== "number") return prompt
  const agent = composerAgentOf(owner)
  return agent === null ? prompt : { ...prompt, agent }
}

/** `prompt` is on its way to the backend, or about to be. */
export function noteSentPrompt(owner: PromptOwner, prompt: SentPrompt): void {
  useUnsentPromptsStore.setState((state) => {
    const sent = selectSent(state, owner)
    const before = sent.find((other) => other.opId === prompt.opId)
    return {
      sent: withList(state.sent, owner, [
        ...sent.filter((other) => other !== before),
        writtenNow(owner, { ...prompt, agent: prompt.agent ?? before?.agent }),
      ]),
    }
  })
  keep(owner)
}

/** What is news of a message on its way. */
export function updateSentPrompt(
  owner: PromptOwner,
  opId: string,
  news: Pick<Partial<SentPrompt>, "admitted" | "sentAt" | "silent">
): void {
  const sent = selectSent(useUnsentPromptsStore.getState(), owner)
  if (!sent.some((prompt) => prompt.opId === opId)) return
  useUnsentPromptsStore.setState((state) => ({
    sent: withList(
      state.sent,
      owner,
      sent.map((prompt) =>
        prompt.opId === opId ? { ...prompt, ...news } : prompt
      )
    ),
  }))
  if ("sentAt" in news) keep(owner)
}

function dropSentPrompt(owner: PromptOwner, opId: string): boolean {
  const sent = selectSent(useUnsentPromptsStore.getState(), owner)
  const left = sent.filter((prompt) => prompt.opId !== opId)
  if (left.length === sent.length) return false
  useUnsentPromptsStore.setState((state) => ({
    sent: withList(state.sent, owner, left),
  }))
  return true
}

/** Stops watching a sent message: it arrived, or its sender settled it. */
export function settleSentPrompt(owner: PromptOwner, opId: string): void {
  if (dropSentPrompt(owner, opId)) keep(owner)
}

/** Stop was pressed: a message of `owner`'s that is out without an answer isn't
 *  sent again. Its sender asks what became of it. */
export function stopSending(owner: PromptOwner): void {
  const sent = selectSent(useUnsentPromptsStore.getState(), owner)
  for (const prompt of sent) {
    if (!prompt.starting && !prompt.admitted) prompt.sending?.abort()
  }
}

/** Lists `prompt` as not sent, and stops watching it. */
export function addUnsentPrompt(
  owner: PromptOwner,
  prompt: UnsentPrompt
): void {
  if (deleted.has(owner)) return
  const sent = selectSent(useUnsentPromptsStore.getState(), owner).find(
    (other) => other.opId === prompt.opId
  )
  const agent = prompt.agent ?? sent?.agent
  const listed = writtenNow(owner, agent ? { ...prompt, agent } : prompt)
  dropSentPrompt(owner, prompt.opId)
  asked.delete(prompt.opId)
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(state.unsent, owner, [
      ...selectUnsent(state, owner).filter(
        (other) => other.opId !== prompt.opId
      ),
      listed,
    ]),
  }))
  keep(owner)
}

/** Takes a message off the list: dropped, sent again, or it arrived. */
export function removeUnsentPrompt(owner: PromptOwner, opId: string): void {
  useUnsentPromptsStore.setState((state) => {
    const unsent = selectUnsent(state, owner)
    const left = unsent.filter((prompt) => prompt.opId !== opId)
    if (left.length === unsent.length) return state
    return { unsent: withList(state.unsent, owner, left) }
  })
  keep(owner)
}

// ── What became of them ─────────────────────────────────────────────────────

/** How long a message isn't shown as "may not have arrived" for the answer. */
const ANSWER_DUE_MS = 5_000
/** Between two questions about a message that is still being sent. */
const STILL_SENDING_MS = 3_000

/** The listed messages the backend was asked about. One whose question failed
 *  stays here until it is listed anew: asking on would fail as well. */
const asked = new Set<string>()

/**
 * What became of a message, by the backend's record of it once it is no longer
 * being sent. Asked until there is an answer; asking sends nothing. `sent` is
 * the last word, whatever the conversation shows. A `not_sent` one goes again
 * under its id, and so does one that couldn't be asked about, which stays as
 * it was: `unconfirmed`. Only an `unknown` one goes again as a new message.
 */
export async function deliveryOnRecord(
  opId: string
): Promise<UnsentDelivery | "sent"> {
  for (;;) {
    let known: PromptDelivery | undefined
    try {
      known = (await acpPromptsSent([opId], { untilAnswered: true }))[opId]
    } catch {
      return "unconfirmed"
    }
    if (known === "sent") return "sent"
    if (known === "notSent") return "not_sent"
    if (known !== "sending") return "unknown"
    await new Promise((resolve) => setTimeout(resolve, STILL_SENDING_MS))
  }
}

function updateUnsentPrompt(
  owner: PromptOwner,
  opId: string,
  news: Partial<UnsentPrompt>
): void {
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(
      state.unsent,
      owner,
      selectUnsent(state, owner).map((prompt) =>
        prompt.opId === opId ? { ...prompt, ...news } : prompt
      )
    ),
  }))
  keep(owner)
}

/**
 * Asks what became of a listed message, and has the list say that: it leaves
 * when it was sent after all. Answers what it found out; `null` when the
 * question is out already, or the message is no longer listed.
 */
export async function askAboutPrompt(
  owner: PromptOwner,
  opId: string
): Promise<UnsentDelivery | "sent" | null> {
  if (asked.has(opId)) return null
  asked.add(opId)
  const isListed = () =>
    selectUnsent(useUnsentPromptsStore.getState(), owner).some(
      (prompt) => prompt.opId === opId
    )
  const due = setTimeout(() => {
    if (isListed()) updateUnsentPrompt(owner, opId, { asking: false })
  }, ANSWER_DUE_MS)
  const known = await deliveryOnRecord(opId)
  clearTimeout(due)
  if (known !== "unconfirmed") asked.delete(opId)
  if (!isListed()) return null
  if (known === "sent") removeUnsentPrompt(owner, opId)
  else updateUnsentPrompt(owner, opId, { delivery: known, asking: false })
  return known
}

/** `prompt` as it is shown while the backend is asked about it, which it is
 *  once a view lists it (`useUnsentPrompts`). */
function toBeAsked(prompt: UnsentPrompt): UnsentPrompt {
  return { ...prompt, delivery: "unconfirmed", asking: true }
}

/** Asks once more about what nobody could say anything of: the user may have
 *  settled since, here or elsewhere, whether the message that took the
 *  conversation to another agent went out. */
export function askAnew(owner: PromptOwner): void {
  const unsent = selectUnsent(useUnsentPromptsStore.getState(), owner)
  for (const prompt of unsent) {
    if (prompt.delivery !== "unknown" || !isOnRecord(prompt)) continue
    updateUnsentPrompt(owner, prompt.opId, toBeAsked(prompt))
  }
}

// ── The queue ───────────────────────────────────────────────────────────────

export function setQueuedPrompts(
  owner: PromptOwner,
  queued: QueuedMessage[]
): void {
  useUnsentPromptsStore.setState((state) =>
    setAside.has(owner)
      ? {
          unsent: withList(state.unsent, owner, [
            ...selectUnsent(state, owner),
            ...queued.map(asUnsent),
          ]),
          queued: withList(state.queued, owner, []),
        }
      : { queued: withList(state.queued, owner, queued) }
  )
  keep(owner)
}

/** A tab shows `owner`: it has a queue (again, after `setQueueAside`). */
export function openQueue(owner: PromptOwner): void {
  setAside.delete(owner)
}

export function setEditedPrompt(
  owner: PromptOwner,
  item: QueuedMessage | null
): void {
  useUnsentPromptsStore.setState((state) => ({
    editing: withValue(state.editing, owner, item),
  }))
}

/** `owner`'s last tab closed. Its queue doesn't start again by itself when
 *  the conversation is next opened: the messages wait as "Not sent". Nor does
 *  one go on being sent that nothing was heard of: it is asked about then. */
export function setQueueAside(owner: PromptOwner): void {
  setAside.add(owner)
  setEditedPrompt(owner, null)
  const state = useUnsentPromptsStore.getState()
  for (const prompt of selectSent(state, owner).filter(isUnanswered)) {
    const [left] = leftOnItsWay(prompt)
    if (!left) settleSentPrompt(owner, prompt.opId)
    else addUnsentPrompt(owner, isOnRecord(left) ? toBeAsked(left) : left)
  }
  const queued = selectQueued(state, owner)
  if (queued.length > 0) setQueuedPrompts(owner, queued)
}

/** The draft got its conversation: what waited there waits here now. */
export function moveWaitingPrompts(
  draft: PromptOwner,
  conversationId: number
): void {
  const state = useUnsentPromptsStore.getState()
  const unsent = selectUnsent(state, draft)
  const queued = selectQueued(state, draft)
  const edited = state.editing[draft] ?? null
  if (unsent.length === 0 && queued.length === 0 && edited === null) return
  useUnsentPromptsStore.setState({
    unsent: withList(withList(state.unsent, draft, []), conversationId, [
      ...unsent,
      ...selectUnsent(state, conversationId),
    ]),
    queued: withList(withList(state.queued, draft, []), conversationId, [
      ...queued,
      ...selectQueued(state, conversationId),
    ]),
    editing: withValue(
      withValue(state.editing, draft, null),
      conversationId,
      edited ?? state.editing[conversationId] ?? null
    ),
  })
  keep(conversationId)
  keep(draft)
}

/** Lists what pages that are gone left for `owner` (`useUnsentPrompts`, when
 *  a view of it opens, which also asks about those that were on their way). */
export function adoptLeftPrompts(owner: PromptOwner): Promise<void> {
  return takeLeftPrompts(owner, (left) => {
    useUnsentPromptsStore.setState((state) => {
      const listed = selectUnsent(state, owner)
      const added = left
        .filter((prompt) => !listed.some(({ opId }) => opId === prompt.opId))
        .map((prompt) =>
          prompt.delivery !== "not_sent" && isOnRecord(prompt)
            ? toBeAsked(prompt)
            : prompt
        )
      if (added.length === 0) return state
      return { unsent: withList(state.unsent, owner, [...added, ...listed]) }
    })
    return keep(owner)
  })
}

/** `owner` is gone for good — a deleted conversation, a closed draft — and
 *  takes its messages along. */
export function forgetPrompts(owner: PromptOwner): void {
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(state.unsent, owner, []),
    sent: withList(state.sent, owner, []),
    queued: withList(state.queued, owner, []),
    editing: withValue(state.editing, owner, null),
  }))
  // A draft is one page's, even where two browser tabs restored the same.
  if (typeof owner === "number") {
    deleted.add(owner)
    forgetWaitingPrompts(owner)
  } else {
    keep(owner)
  }
}

/** Conversation ids are one backend's. What is stored stays: it is kept by
 *  backend. */
export function resetUnsentPrompts(): void {
  setAside.clear()
  deleted.clear()
  asked.clear()
  useUnsentPromptsStore.setState({
    unsent: {},
    sent: {},
    queued: {},
    editing: {},
  })
}
registerBackendScopedStoreReset(resetUnsentPrompts)

/**
 * How a failed send call is told. A refusal, or a failure before the call
 * went out, means the message never reached the agent. A call that went out
 * and whose answer was lost on the way (the link dropped, a timeout) says
 * nothing.
 */
export function deliveryOfFailedSend(
  error: unknown,
  dispatched: boolean
): UnsentDelivery {
  if (!dispatched) return "not_sent"
  if (asDeliveryUnknownError(error)) return "unknown"
  return isAnswerLost(error) ? "unconfirmed" : "not_sent"
}

type Transcript = NonNullable<ConversationRuntimeSession["transcript"]>
type Turn = Transcript["turns"][number]

/** The last message of the user's. */
function lastMessage(transcript: Transcript | null | undefined) {
  const items = transcript?.items ?? []
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]
    if (item.type === "user_message" && !isAgentDelivery(item)) return item
  }
  return null
}

/** The turn of the message sent under `opId`, if the transcript has it. */
function turnOfPrompt(transcript: Transcript, opId: string): Turn | null {
  // From the end: that is where a message on its way is.
  for (let i = transcript.items.length - 1; i >= 0; i--) {
    const item = transcript.items[i]
    if (item.type !== "user_message" || item.op_id !== opId) continue
    return transcript.turns.find((t) => t.turn_id === item.turn_id) ?? null
  }
  return null
}

function endedBadly(turn: Turn): boolean {
  return Boolean(turn.failure) || turn.stop_reason === "cancelled"
}

/**
 * What the transcript says of a sent message. The backend reports a prompt
 * the agent refused, or lost, as a turn that failed, and one stopped before
 * the agent took it as a cancelled turn, mostly without the message in it:
 *  - `settled`: no longer pending here: it arrived, or was rolled back;
 *  - `waiting`: nothing to say yet, or its sender hasn't been answered and it
 *    isn't shown;
 *  - `moved`: it went out, and the conversation has another connection since
 *    (Codeg was started anew, or another agent took over), which doesn't show
 *    it so far;
 *  - `recorded`: the same, and a newer message is there without the id it was
 *    sent under, as a history has none;
 *  - anything else: its turn ended badly, for the reason given. Where the
 *    transcript has the message all the same, only the backend's record says
 *    whether the agent took it (`deliveryOnRecord`).
 */
export function sentPromptVerdict(
  session: ConversationRuntimeSession | null | undefined,
  sent: Omit<SentPrompt, "draft" | "modeId">
): "waiting" | "settled" | "moved" | "recorded" | { reason: string | null } {
  if (!session) return "waiting"
  const { transcript } = session
  if (!session.optimisticTurns.some((turn) => turn.id === sent.opId)) {
    const turn =
      transcript && isOnRecord(sent)
        ? turnOfPrompt(transcript, sent.opId)
        : null
    if (!turn) return isUnanswered(sent) ? "waiting" : "settled"
    if (!turn.stop_reason) return "waiting"
    return endedBadly(turn)
      ? { reason: turn.failure?.message ?? null }
      : "settled"
  }
  if (!transcript) return "waiting"
  const turn = transcript.turns[transcript.turns.length - 1]
  if (turn && !turn.stop_reason) return "waiting"
  if (
    turn &&
    turn.turn_id !== sent.afterTurn &&
    turn.origin !== "agent" &&
    endedBadly(turn) &&
    !transcript.items.some(
      (item) => item.type === "user_message" && item.turn_id === turn.turn_id
    )
  ) {
    return { reason: turn.failure?.message ?? null }
  }
  if (
    !sent.admitted ||
    !isOnRecord(sent) ||
    !sent.connectionId ||
    transcript.connectionId === sent.connectionId
  ) {
    return "waiting"
  }
  const last = lastMessage(transcript)
  return last && !last.op_id && last.id !== sent.afterMessage
    ? "recorded"
    : "moved"
}

/** Whether the transcript holds the message sent under `opId`. */
export function transcriptHoldsPrompt(
  session: ConversationRuntimeSession | null | undefined,
  opId: string
): boolean {
  return (session?.transcript?.items ?? []).some(
    (item) => item.type === "user_message" && item.op_id === opId
  )
}

/** How much earlier than `sentAt` a history may have the message: some keep
 *  whole seconds, and the page's clock isn't quite the server's. No turn comes
 *  and goes in it, so the message before is an older one. */
const WRITTEN_EARLIER_MS = 5_000

/** Built-in agents whose history Codeg writes itself, as it does a custom
 *  one's (Rust `AgentType::uses_acp_transcript`). */
const CODEG_WRITES: ReadonlySet<AgentType> = new Set<AgentType>([
  "trae",
  "command_code",
  "minimax_code",
])

function wordsOf(blocks: readonly { type: string; text?: unknown }[]): string {
  return blocks
    .flatMap(({ type, text }) => (type === "text" ? [String(text)] : []))
    .join("\n")
    .replace(/\r\n/g, "\n")
    .trim()
}

/**
 * Whether the agent's own history has `prompt`, of which nobody can say
 * whether it arrived: the same words, written down since it was sent, under no
 * id of ours. Most agents confirm a message only as its turn ends, so nobody
 * can say of one whose turn Codeg's closing cut off, however long the agent
 * worked on it.
 *
 * What Codeg wrote down says nothing: that is done before the message goes out,
 * and such an agent may have forgotten the session.
 */
export function historyShowsPrompt(
  session: ConversationRuntimeSession | null | undefined,
  { agent, delivery, draft, sentAt }: UnsentPrompt
): boolean {
  const transcript = session?.transcript
  if (!transcript || delivery !== "unknown" || sentAt === undefined) {
    return false
  }
  const words = wordsOf(draft.blocks)
  if (words === "") return false
  const agentWrote = (id: ItemId) => {
    // Its session's: the conversation may be with another one by now.
    const kind = agentOf(sessionsOf(transcript), id) ?? agent
    return !kind || !(isCustomAgentType(kind) || CODEG_WRITES.has(kind))
  }
  return transcript.items.some(
    (item) =>
      item.type === "user_message" &&
      !item.op_id &&
      item.at !== undefined &&
      Date.parse(item.at) >= sentAt - WRITTEN_EARLIER_MS &&
      wordsOf(item.content) === words &&
      agentWrote(item.id)
  )
}

/** Whether `prompt` may be the message of the conversation's last turn, so that
 *  sending it again is going on with that one. One that never went out waited
 *  behind that turn, and one without `sentAt` was a note for it. */
export function mayHaveBegunTurn({ delivery, sentAt }: UnsentPrompt): boolean {
  return delivery !== "not_sent" && sentAt !== undefined
}

/** The conversation's last user message as the runtime session shows it. */
export function lastMessageOf(
  session: ConversationRuntimeSession | null | undefined
): string | null {
  return lastMessage(session?.transcript)?.id ?? null
}

/** The conversation's latest turn as the runtime session shows it. */
export function latestTurnOf(
  session: ConversationRuntimeSession | null | undefined
): TurnId | null {
  const turns = session?.transcript?.turns
  return turns?.[turns.length - 1]?.turn_id ?? null
}
