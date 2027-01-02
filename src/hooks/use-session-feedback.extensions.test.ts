/**
 * Pull-channel notes and extensions (plan §7.3 "MCP pull feedback"): a note
 * was admitted when it was submitted, so "resend" no longer pushes its text
 * into the prompt queue — it trades the note for a one-time prompt handle
 * (`exchange_session_feedback_handle`) and the queue sends that. With no
 * handle to be had, the resend is the ordinary prompt it always was.
 */

import { act, renderHook, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type {
  ConnectionStatus,
  EventEnvelope,
  FeedbackItem,
  PromptReroute,
} from "@/lib/types"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

// Capture the handler `useAcpEvent` registers so tests can fire events.
const events = vi.hoisted(() => ({
  handler: null as ((env: EventEnvelope) => void) | null,
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpEvent: (handler: (env: EventEnvelope) => void) => {
    events.handler = handler
  },
}))

// Stable `t` (a fresh instance per render can loop t-dependent effects).
const stableT = (key: string) => key
vi.mock("next-intl", () => ({
  useTranslations: () => stableT,
}))

vi.mock("sonner", () => ({
  toast: {
    error: vi.fn(),
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    dismiss: vi.fn(),
  },
}))

import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import { toast } from "sonner"

import { useSessionFeedback } from "./use-session-feedback"

function note(id: string, text: string): FeedbackItem {
  return { id, text, created_at: "2026-12-07T09:00:00Z", status: "pending" }
}

function textDisplay(text: string) {
  return { text, blocks: [{ type: "text" as const, text }] }
}

let backend: MockTransport

beforeEach(() => {
  vi.clearAllMocks()
  events.handler = null
  backend = createMockTransport()
})

/** Mount on a session holding `notes`, unread. */
async function mountWith(
  notes: FeedbackItem[],
  extensionsEnabled = true,
  connStatus: ConnectionStatus = "prompting"
): Promise<{
  result: { current: ReturnType<typeof useSessionFeedback> }
  onResendAsPrompt: ReturnType<typeof vi.fn>
  onResendExchange: ReturnType<typeof vi.fn>
}> {
  backend.answer("acp_get_session_snapshot", {
    feedback_tool_available: true,
    feedback: notes,
  })
  const onResendAsPrompt = vi.fn()
  const onResendExchange = vi.fn()
  const { result } = renderHook(() =>
    useSessionFeedback({
      connectionId: "c1",
      connStatus,
      enabled: true,
      extensionsEnabled,
      onResendAsPrompt,
      onResendExchange,
    })
  )
  await waitFor(() => expect(result.current.notes).toHaveLength(notes.length))
  return { result, onResendAsPrompt, onResendExchange }
}

describe("useSessionFeedback", () => {
  it("resends an unread note through exchange_session_feedback_handle", async () => {
    const held: PromptReroute = {
      handle: "ph-1",
      display: textDisplay("use pnpm (and run the PROJ-142 checks)"),
    }
    backend.answer("exchange_session_feedback_handle", held)
    const { result, onResendAsPrompt } = await mountWith([
      note("n1", "use pnpm"),
    ])

    act(() => result.current.resendNote("n1"))

    await waitFor(() => expect(onResendAsPrompt).toHaveBeenCalledTimes(1))
    expect(onResendAsPrompt).toHaveBeenCalledWith(held)
    expect(
      backend
        .callsTo("exchange_session_feedback_handle")
        .map((call) => call.args)
    ).toEqual([{ connectionId: "c1", feedbackId: "n1" }])
    // Retired like any resend; a second click sends nothing more.
    expect(result.current.notes).toHaveLength(0)
    act(() => result.current.resendNote("n1"))
    expect(backend.callsTo("exchange_session_feedback_handle")).toHaveLength(1)
  })

  it("resends the display text when the exchange answers no handle", async () => {
    backend.answer("exchange_session_feedback_handle", {
      handle: null,
      display: textDisplay("use pnpm"),
    })
    const first = await mountWith([note("n1", "use pnpm")])
    act(() => first.result.current.resendNote("n1"))
    await waitFor(() =>
      expect(first.onResendAsPrompt).toHaveBeenCalledWith(
        {
          handle: null,
          display: textDisplay("use pnpm"),
        },
        undefined
      )
    )

    // With the switch off nothing is exchanged: the note's own text goes, at
    // once, exactly as before extensions.
    const off = await mountWith([note("n2", "and run the tests")], false)
    act(() => off.result.current.resendNote("n2"))
    expect(off.onResendAsPrompt).toHaveBeenCalledWith(
      {
        handle: null,
        display: textDisplay("and run the tests"),
      },
      undefined
    )
    expect(backend.callsTo("exchange_session_feedback_handle")).toHaveLength(1)

    // No handle this time: the display text is never resent in the
    // original's place, and the user is told. A failure worth a retry brings
    // the note back as the unread note it still is; the queue's flush was
    // held only while the exchange was in flight.
    backend.failOnce("exchange_session_feedback_handle", "connection reset")
    // (A resend is offered once the turn is over: the session is idle.)
    const failed = await mountWith(
      [note("n3", "check the logs")],
      true,
      "connected"
    )
    act(() => failed.result.current.resendNote("n3"))
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        "resendFailed",
        expect.objectContaining({ description: "connection reset" })
      )
    )
    expect(failed.onResendAsPrompt).not.toHaveBeenCalled()
    await waitFor(() =>
      expect(failed.result.current.notes.map((n) => n.id)).toEqual(["n3"])
    )
    await waitFor(() =>
      expect(failed.onResendExchange.mock.calls).toEqual([[true], [false]])
    )

    // A definitive refusal (the note is gone) brings nothing back.
    backend.failOnce(
      "exchange_session_feedback_handle",
      "prompt handle rejected: the note is gone"
    )
    const gone = await mountWith(
      [note("n4", "and the metrics")],
      true,
      "connected"
    )
    act(() => gone.result.current.resendNote("n4"))
    await waitFor(() =>
      expect(gone.onResendExchange.mock.calls).toEqual([[true], [false]])
    )
    expect(gone.onResendAsPrompt).not.toHaveBeenCalled()
    expect(gone.result.current.notes).toHaveLength(0)
  })

  it("shows the reason of a denied note", async () => {
    backend.answer("submit_session_feedback", {
      kind: "denied",
      reason: "notes about PROJ-142 go to the board",
      extension: "acme.board",
    })
    const { result, onResendAsPrompt } = await mountWith([])
    await waitFor(() => expect(result.current.canSubmit).toBe(true))

    act(() => result.current.openDialog())
    await act(async () => {
      await result.current.submit("move PROJ-142 to review")
    })

    expect(toast.warning).toHaveBeenCalledWith(
      "noteDenied",
      expect.objectContaining({
        description: "notes about PROJ-142 go to the board",
      })
    )
    // Nothing recorded, nothing resent; the dialog keeps the text.
    expect(result.current.notes).toHaveLength(0)
    expect(onResendAsPrompt).not.toHaveBeenCalled()
    expect(result.current.dialogOpen).toBe(true)
  })

  it("sends on what the backend holds once the turn is over", async () => {
    const held: PromptReroute = {
      handle: "ph-1",
      display: textDisplay("use pnpm (and run the PROJ-142 checks)"),
    }
    backend.answer("submit_session_feedback", { kind: "rerouted", ...held })
    const { result, onResendAsPrompt } = await mountWith([])
    await waitFor(() => expect(result.current.canSubmit).toBe(true))

    act(() => result.current.openDialog())
    await act(async () => {
      await result.current.submit("use pnpm")
    })

    expect(onResendAsPrompt).toHaveBeenCalledExactlyOnceWith(held)
    expect(toast.info).toHaveBeenCalledExactlyOnceWith("turnEndedResent")
    expect(result.current.dialogOpen).toBe(false)
  })

  it("keeps every queued resend after the first is sent", async () => {
    backend.answerOnce("exchange_session_feedback_handle", {
      handle: "ph-1",
      display: textDisplay("use pnpm"),
    })
    const second = backend.defer("exchange_session_feedback_handle")
    const { result, onResendAsPrompt } = await mountWith([
      note("n1", "use pnpm"),
      note("n2", "and run the tests"),
    ])

    act(() => {
      result.current.resendNote("n1")
      result.current.resendNote("n2")
    })
    await waitFor(() => expect(onResendAsPrompt).toHaveBeenCalledTimes(1))

    // The first resend goes out: a new turn starts, which clears the notes.
    await waitFor(() => expect(events.handler).toBeTruthy())
    act(() =>
      events.handler?.({
        seq: 0,
        connection_id: "c1",
        type: "user_message",
        message_id: "m-1",
        blocks: [{ type: "text", text: "use pnpm" }],
      } as EventEnvelope)
    )
    expect(result.current.notes).toHaveLength(0)

    // The second one still gets its own handle and is queued.
    await act(async () => {
      second.resolve({
        handle: "ph-2",
        display: textDisplay("and run the tests"),
      })
    })
    await waitFor(() => expect(onResendAsPrompt).toHaveBeenCalledTimes(2))
    expect(
      onResendAsPrompt.mock.calls.map(([resend]) => resend.handle)
    ).toEqual(["ph-1", "ph-2"])
  })
})
