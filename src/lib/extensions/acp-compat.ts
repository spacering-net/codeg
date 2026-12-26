/**
 * The compatibility layer between the extension-aware ACP commands and the
 * callers written before them (plan §11.4 "CP0 does not change behavior";
 * `contract-draft/acp-callers-P.md`, `acp-callers-L.md`).
 *
 * The backend now answers `acp_prompt`, `submit_session_feedback`,
 * `acp_respond_permission` and `personal_agent_respond_permission` with an
 * outcome instead of `null` / a bare value. These functions turn an outcome
 * back into exactly what the old callers expect — the same return value, or
 * the same rejection they already handle — so none of them changes.
 *
 * An answer in the old shape (an older remote codeg-server) is read as the
 * old success, so a newer window keeps working against an older backend.
 *
 * Pure: no transport, no React. `@/lib/api` uses them.
 */

import type { PromptRewindTarget } from "@/lib/api"
import { TurnBusyError } from "@/lib/turn-busy"
import type {
  FeedbackItem,
  FeedbackSubmitOutcome,
  PermissionSettlement,
  PromptDenial,
  PromptDisplayCopy,
  PromptDraft,
  PromptHandle,
  PromptInputBlock,
  PromptReroute,
  PromptSendOutcome,
} from "@/lib/types"

/** The backend's `NoActiveTurn` text, which `isNoActiveTurnRejection` reads
 *  (`no active turn` substring). A rerouted note is rejected with it, as the
 *  backend itself did before extensions. */
export const NO_ACTIVE_TURN_FEEDBACK_MESSAGE =
  "no active turn to send feedback to"

/**
 * An extension refused a prompt or a note (`denied`). Nothing changed on the
 * backend. `message` is the extension's reason, so callers that show
 * `toErrorMessage(error)` show the reason.
 */
export class PromptDeniedError extends Error {
  readonly reason: string
  /** The refusing extension's instance id, when the backend named it. */
  readonly extension: string | null
  /** What the person wrote, when the refused send was a held prompt's handle
   *  (CCR X3-3); `null` otherwise — the caller still has its own draft. */
  readonly original: PromptDisplayCopy | null
  /** Not refused but stopped while it was admitted: nothing went out, and
   *  there is no refusal to tell about. */
  readonly cancelled: boolean

  constructor(denial: PromptDenial) {
    super(denial.reason)
    this.name = "PromptDeniedError"
    this.reason = denial.reason
    this.extension = denial.extension ?? null
    this.original = denial.original ?? null
    this.cancelled = denial.cancelled ?? false
  }
}

/** A send that continues a cut-off turn came second: another message had gone
 *  out, so this one was not sent (`alreadyContinued`). */
export class AlreadyContinuedError extends Error {
  constructor() {
    super("the turn was already continued")
    this.name = "AlreadyContinuedError"
  }
}

/**
 * What goes back into the composer when an extension refused a send: the
 * person's own draft the backend handed back with a refused handle send
 * (whose queue row only had the approved display copy), else the blocks that
 * were sent, as before.
 */
export function deniedDraftBlocks(
  error: PromptDeniedError,
  sent: PromptInputBlock[]
): PromptInputBlock[] {
  return error.original ? draftFromDisplayCopy(error.original).blocks : sent
}

/**
 * A permission answer was refused (`invalidState`): the request is still
 * open and its card must stay. `message` is the backend's reason. Only an
 * extension's answer can be refused, so a person's answer never sees this.
 */
export class PermissionAnswerRefusedError extends Error {
  readonly reason: string

  constructor(reason: string) {
    super(reason)
    this.name = "PermissionAnswerRefusedError"
    this.reason = reason
  }
}

function kindOf(value: unknown): string | null {
  if (!value || typeof value !== "object") return null
  const kind = (value as { kind?: unknown }).kind
  return typeof kind === "string" ? kind : null
}

/**
 * Read `acp_prompt`'s answer as an outcome. `null` (an older backend) and
 * unknown kinds read as `admitted`: the backend took the prompt.
 */
export function readPromptOutcome(raw: unknown): PromptSendOutcome {
  switch (kindOf(raw)) {
    case "rerouted":
    case "denied":
    case "alreadyContinued":
      return raw as PromptSendOutcome
    case "admitted": {
      const id = (raw as { conversationId?: unknown }).conversationId
      return {
        kind: "admitted",
        conversationId: typeof id === "number" ? id : null,
      }
    }
    default:
      return { kind: "admitted", conversationId: null }
  }
}

/**
 * Read `submit_session_feedback`'s answer as an outcome. A bare
 * `FeedbackItem` (an older backend) reads as `submitted`.
 */
export function readFeedbackOutcome(raw: unknown): FeedbackSubmitOutcome {
  switch (kindOf(raw)) {
    case "submitted":
    case "rerouted":
    case "denied":
      return raw as FeedbackSubmitOutcome
    default:
      return { kind: "submitted", item: raw as FeedbackItem }
  }
}

/**
 * Read a permission answer's result. `null` (an older backend) and unknown
 * kinds read as `settled`: the old answer meant "taken".
 */
export function readPermissionSettlement(raw: unknown): PermissionSettlement {
  switch (kindOf(raw)) {
    case "notFound":
      return { kind: "notFound" }
    case "invalidState": {
      const reason = (raw as { reason?: unknown }).reason
      return {
        kind: "invalidState",
        reason: typeof reason === "string" ? reason : "",
      }
    }
    default:
      return { kind: "settled" }
  }
}

/**
 * `acpPrompt`'s old contract: resolve when the prompt went out, reject
 * otherwise. `admitted` → done; `denied` → {@link PromptDeniedError} (shown
 * like any failed send); `rerouted` (never with the switch off: it replaces
 * `TurnInProgress` only after an extension admitted the prompt) →
 * `TurnBusyError`, the "turn in progress" path. The error carries the held
 * prompt ({@link heldPromptOf}): the conversation view queues its handle and
 * display copy; a caller that does not know handles queues the draft as it
 * always did. `alreadyContinued` → {@link AlreadyContinuedError}, only for a
 * send that asked to continue a cut-off turn.
 */
export function admittedOrThrow(outcome: PromptSendOutcome): void {
  switch (outcome.kind) {
    case "admitted":
      return
    case "rerouted":
      // Rejected exactly as a busy turn always was; a caller that queues
      // handles reads the held prompt off it (`heldPromptOf`).
      throw holdingPrompt(new TurnBusyError(), outcome)
    case "denied":
      throw new PromptDeniedError(outcome)
    case "alreadyContinued":
      throw new AlreadyContinuedError()
  }
}

/**
 * `submitSessionFeedback`'s old contract: the stored note, or a rejection.
 * `submitted` → its item, unchanged; `rerouted` → the old `NoActiveTurn`
 * rejection (the dialog resends the draft as a prompt, the composer and the
 * queued steer queue it, as before); `denied` → {@link PromptDeniedError}.
 */
export function feedbackItemOrThrow(
  outcome: FeedbackSubmitOutcome
): FeedbackItem {
  switch (outcome.kind) {
    case "submitted":
      return outcome.item
    case "rerouted":
      // The old `NoActiveTurn` rejection either way; with a handle it also
      // carries the held prompt (`heldPromptOf`) for the caller to queue.
      throw holdingPrompt(new Error(NO_ACTIVE_TURN_FEEDBACK_MESSAGE), outcome)
    case "denied":
      throw new PromptDeniedError(outcome)
  }
}

/**
 * A prompt or note the backend admitted but did not consume, held for a later
 * send (plan §7.3): its one-time handle and the approved display copy. The
 * composer queues these instead of the draft and sends the handle back as
 * `acp_prompt`'s `promptHandle`.
 */
export interface HeldPrompt {
  handle: PromptHandle
  display: PromptDisplayCopy
}

/** The held prompt each rerouted rejection stands for. Kept beside the error
 *  rather than on it, so the rejection itself is exactly the old one. */
const heldPrompts = new WeakMap<object, HeldPrompt>()

function holdingPrompt<E extends Error>(error: E, reroute: PromptReroute): E {
  if (reroute.handle) {
    heldPrompts.set(error, { handle: reroute.handle, display: reroute.display })
  }
  return error
}

/**
 * The held prompt a rejection from {@link admittedOrThrow} or
 * {@link feedbackItemOrThrow} carries; `null` for every other error, and for
 * a reroute without a handle (nothing was admitted — the caller resends its
 * own draft, as before extensions).
 */
export function heldPromptOf(error: unknown): HeldPrompt | null {
  if (!error || typeof error !== "object") return null
  return heldPrompts.get(error) ?? null
}

/**
 * A display copy as a queued draft: what the queue row shows and what the
 * optimistic message is built from when the handle goes out. The backend
 * ignores the blocks of a send that carries a handle.
 */
export function draftFromDisplayCopy(display: PromptDisplayCopy): PromptDraft {
  const blocks: PromptInputBlock[] = display.blocks.map((block) =>
    block.type === "image"
      ? { type: "image", data: block.data, mime_type: block.mime_type }
      : { type: "text", text: block.text }
  )
  return {
    blocks: blocks.length > 0 ? blocks : [{ type: "text", text: display.text }],
    displayText: display.text,
  }
}

/** What a send asks `acp_prompt` for (`acpPromptOutcome`'s arguments). */
export interface PromptSendRequest {
  folderId?: number | null
  conversationId?: number | null
  clientMessageId?: string | null
  rewind?: PromptRewindTarget | null
  promptHandle?: PromptHandle | null
  /** The message continues a turn that Codeg's closing cut off. */
  continuesCutOff?: boolean
}

/**
 * `acpPromptOutcome`'s arguments for a send. A handle goes out without the
 * blocks (the backend sends what it holds; the display copy's images would
 * only weigh the request down) and never with an edited message's `rewind`:
 * an edit is new content, so it is admitted afresh. Without a handle the
 * request is the one sends have always made.
 */
export function promptSendArgs(
  blocks: PromptInputBlock[],
  request: PromptSendRequest = {}
): {
  blocks: PromptInputBlock[]
  options: {
    folderId: number | null
    conversationId: number | null
    clientMessageId: string | null
    rewind: PromptRewindTarget | null
    promptHandle: PromptHandle | null
    continuesCutOff?: boolean
  }
} {
  const rewind = request.rewind ?? null
  const promptHandle = rewind ? null : (request.promptHandle ?? null)
  return {
    blocks: promptHandle ? [] : blocks,
    options: {
      folderId: request.folderId ?? null,
      conversationId: request.conversationId ?? null,
      clientMessageId: request.clientMessageId ?? null,
      rewind,
      promptHandle,
      ...(request.continuesCutOff ? { continuesCutOff: true } : {}),
    },
  }
}

/**
 * The reason to show under a permission card whose answer was refused
 * (plan deltas D52): the card stays, with this line under it. `null` for any
 * other failure, which is reported as before.
 */
export function permissionRefusalOf(error: unknown): string | null {
  return error instanceof PermissionAnswerRefusedError ? error.reason : null
}

/**
 * The answer a permission card acts on: `settled` and `notFound` clear the
 * card as `null` did before (`notFound`: the request is gone — answered
 * elsewhere, withdrawn or ended — and no event would clear a stale card);
 * `invalidState` → {@link PermissionAnswerRefusedError}, the card stays.
 */
export function settledOrThrow(
  settlement: PermissionSettlement
): PermissionSettlement {
  if (settlement.kind === "invalidState") {
    throw new PermissionAnswerRefusedError(settlement.reason)
  }
  return settlement
}

/**
 * `acpRespondPermission`'s and `personalAgentRespondPermission`'s old
 * contract: when the card may go ({@link settledOrThrow}) resolve with
 * `null`, the value both commands answered before extensions; otherwise
 * throw as {@link settledOrThrow} does. Typed `void`, as the callers always
 * saw it.
 */
export function permissionAnswerOrThrow(
  settlement: PermissionSettlement
): void {
  settledOrThrow(settlement)
  return null as unknown as void
}
