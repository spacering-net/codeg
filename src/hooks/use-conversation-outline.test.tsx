import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { StrictMode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const api = vi.hoisted(() => ({
  getTranscriptOutline: vi.fn(),
  getConversationTranscriptOutline: vi.fn(),
}))

vi.mock("@/lib/api/transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/transcript")>()),
  getTranscriptOutline: api.getTranscriptOutline,
}))
vi.mock("@/lib/api/history-transcript", () => ({
  getConversationTranscriptOutline: api.getConversationTranscriptOutline,
}))
vi.mock("@/lib/session-files", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/session-files")>()
  return { ...actual, warmTurnFileChanges: vi.fn(actual.warmTurnFileChanges) }
})

import type { OlderCursor, TranscriptPage } from "@/lib/agent-contract"
import { STALE_TRANSCRIPT_CURSOR } from "@/lib/api/transcript"
import { warmTurnFileChanges } from "@/lib/session-files"
import {
  useConversationOutline,
  type ConversationOutlineRequest,
  type ConversationOutlineState,
} from "./use-conversation-outline"

const mockWarm = vi.mocked(warmTurnFileChanges)

const TEXT = {
  attachedResources: "Attached",
  toolCallFailed: "Failed",
  pageHandoffName: () => "page",
}
const LOADED = {}

function cursor(before: number, hash = `h${before}`): OlderCursor {
  return { before, prefix_hash: hash, user_messages: before }
}

/** The first `count` turns, a prompt each: `u0` in `t0`, and so on. */
function outlineOf(count: number): TranscriptPage {
  const places = Array.from({ length: count }, (_, index) => index)
  return {
    seq: 1,
    turns: places.map((n) => ({
      turn_id: `t${n}`,
      attempt: 1,
      stop_reason: "end_turn" as const,
    })),
    items: places.map((n) => ({
      id: `u${n}`,
      turn_id: `t${n}`,
      status: "completed" as const,
      type: "user_message" as const,
      source: "prompt" as const,
      content: [{ type: "text" as const, text: `prompt ${n}` }],
    })),
  }
}

const idsTo = (count: number) =>
  Array.from({ length: count }, (_, index) => `u${index}`)

/** A history window starting at turn `before`. */
function request(
  before: number,
  overrides: Partial<ConversationOutlineRequest> = {}
): ConversationOutlineRequest {
  return {
    connectionId: null,
    rowId: 7,
    loaded: LOADED,
    older: before > 0 ? cursor(before) : null,
    enabled: true,
    text: TEXT,
    onStale: () => {},
    ...overrides,
  }
}

function render(initialProps: ConversationOutlineRequest) {
  return renderHook(
    (props: ConversationOutlineRequest) => useConversationOutline(props),
    { initialProps }
  )
}

function readyIds(state: ConversationOutlineState): string[] | null {
  return state.status === "ready"
    ? state.earlier.turns.map((turn) => turn.id)
    : null
}

function deferred<T>() {
  let resolve: (value: T) => void = () => {}
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

const history = api.getConversationTranscriptOutline

beforeEach(() => {
  history.mockReset()
  api.getTranscriptOutline.mockReset()
})

afterEach(() => {
  cleanup()
})

describe("useConversationOutline", () => {
  it("fetches nothing while disabled or with nothing above the window", () => {
    const { result, rerender } = render(request(4, { enabled: false }))
    expect(result.current.state).toEqual({ status: "idle" })
    rerender(request(0))
    expect(result.current.state).toEqual({ status: "idle" })
    expect(history).not.toHaveBeenCalled()
  })

  it("loads the history above the window", async () => {
    history.mockResolvedValue(outlineOf(4))
    const { result } = render(request(4))
    expect(result.current.state).toEqual({ status: "loading" })
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(history).toHaveBeenCalledWith(7, cursor(4))
    expect(readyIds(result.current.state)).toEqual(idsTo(4))
    expect(api.getTranscriptOutline).not.toHaveBeenCalled()
  })

  it("reads a live window from its connection", async () => {
    api.getTranscriptOutline.mockResolvedValue(outlineOf(4))
    const { result } = render(request(4, { connectionId: "conn-1" }))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(api.getTranscriptOutline).toHaveBeenCalledWith("conn-1", cursor(4))
    expect(history).not.toHaveBeenCalled()
  })

  // Parsing a long history in the render that groups it froze the page.
  it("serves the history once its edits are parsed", async () => {
    const parsing: { done?: () => void } = {}
    mockWarm.mockImplementationOnce((turns, done) => {
      expect(turns.map((turn) => turn.id)).toEqual(idsTo(4))
      parsing.done = done
    })
    history.mockResolvedValue(outlineOf(4))
    const { result } = render(request(4))
    await waitFor(() => expect(parsing.done).toBeDefined())
    expect(result.current.state).toEqual({ status: "loading" })
    act(() => parsing.done?.())
    expect(readyIds(result.current.state)).toEqual(idsTo(4))
    expect(history).toHaveBeenCalledTimes(1)
  })

  it("keeps serving the window as older pages are prepended", async () => {
    history.mockResolvedValue(outlineOf(4))
    const { result, rerender } = render(request(4))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    rerender(request(2))
    expect(readyIds(result.current.state)).toEqual(idsTo(2))
    expect(history).toHaveBeenCalledTimes(1)
  })

  it("keeps serving a transcript loaded again at the same cursor", async () => {
    history.mockResolvedValue(outlineOf(4))
    const { result, rerender } = render(request(4))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    rerender(request(4, { loaded: {} }))
    expect(readyIds(result.current.state)).toEqual(idsTo(4))
    expect(history).toHaveBeenCalledTimes(1)
  })

  // A rewind, a reset, a switch to another source: fewer turns above the
  // window, and not known to be the ones outlined.
  it("fetches again for a transcript loaded again elsewhere", async () => {
    history.mockResolvedValueOnce(outlineOf(4))
    const { result, rerender } = render(request(4))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    const refetch = deferred<TranscriptPage>()
    history.mockReturnValueOnce(refetch.promise)
    rerender(request(2, { loaded: {} }))
    expect(result.current.state).toEqual({ status: "loading" })
    expect(history).toHaveBeenLastCalledWith(7, cursor(2))
    await act(async () => refetch.resolve(outlineOf(2)))
    expect(readyIds(result.current.state)).toEqual(idsTo(2))
  })

  it("asks for the transcript again when its cursor is stale", async () => {
    history.mockRejectedValueOnce({
      code: "invalid_input",
      message: "the transcript changed before turn 4; reload the snapshot",
      i18n_key: STALE_TRANSCRIPT_CURSOR,
    })
    const onStale = vi.fn()
    const { result, rerender } = render(request(4, { onStale }))
    await waitFor(() => expect(result.current.state.status).toBe("error"))
    expect(onStale).toHaveBeenCalledTimes(1)
    // Not fetched again for the same window…
    expect(history).toHaveBeenCalledTimes(1)
    // …until the transcript is there again.
    history.mockResolvedValueOnce(outlineOf(3))
    rerender(request(3, { onStale, loaded: {} }))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(readyIds(result.current.state)).toEqual(idsTo(3))
    expect(onStale).toHaveBeenCalledTimes(1)
  })

  it("retries a failed fetch on request", async () => {
    history.mockRejectedValueOnce(new Error("offline"))
    const onStale = vi.fn()
    const { result } = render(request(4, { onStale }))
    await waitFor(() => expect(result.current.state.status).toBe("error"))
    expect(onStale).not.toHaveBeenCalled()
    history.mockResolvedValueOnce(outlineOf(4))
    act(() => result.current.retry())
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(history).toHaveBeenCalledTimes(2)
  })

  it("fetches for the current window once a fetch for an older one lands", async () => {
    const first = deferred<TranscriptPage>()
    history.mockReturnValueOnce(first.promise)
    const { result, rerender } = render(request(4))
    // The transcript was loaded again further down while the fetch was out.
    rerender(request(6, { loaded: {} }))
    expect(history).toHaveBeenCalledTimes(1)
    history.mockResolvedValueOnce(outlineOf(6))
    await act(async () => first.resolve(outlineOf(4)))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(history).toHaveBeenCalledTimes(2)
    expect(history).toHaveBeenLastCalledWith(7, cursor(6))
    expect(readyIds(result.current.state)).toEqual(idsTo(6))
  })

  it("fetches once under StrictMode's doubled effects", async () => {
    history.mockResolvedValue(outlineOf(4))
    const props = request(4)
    const { result } = renderHook(() => useConversationOutline(props), {
      wrapper: StrictMode,
    })
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(history).toHaveBeenCalledTimes(1)
  })

  it("never serves one conversation's outline to another", async () => {
    history.mockResolvedValueOnce(outlineOf(4))
    const { result, rerender } = render(request(4))
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    const other = deferred<TranscriptPage>()
    history.mockReturnValueOnce(other.promise)
    // The same cursor, another conversation.
    rerender(request(4, { rowId: 8 }))
    expect(result.current.state).toEqual({ status: "loading" })
    expect(history).toHaveBeenLastCalledWith(8, cursor(4))
    await act(async () => other.resolve(outlineOf(4)))
    expect(result.current.state.status).toBe("ready")
  })

  it("keeps a fetch that lands while the panel is closed", async () => {
    const pending = deferred<TranscriptPage>()
    history.mockReturnValueOnce(pending.promise)
    const { result, rerender } = render(request(4))
    rerender(request(4, { enabled: false }))
    expect(result.current.state).toEqual({ status: "idle" })
    await act(async () => pending.resolve(outlineOf(4)))
    rerender(request(4))
    expect(readyIds(result.current.state)).toEqual(idsTo(4))
    expect(history).toHaveBeenCalledTimes(1)
  })

  it("doesn't fail the current window over an older window's failed fetch", async () => {
    const old = deferred<void>()
    history.mockReturnValueOnce(
      old.promise.then(() => Promise.reject(new Error("offline")))
    )
    const { result, rerender } = render(request(4))
    rerender(request(6, { loaded: {} }))
    history.mockResolvedValueOnce(outlineOf(6))
    await act(async () => old.resolve())
    await waitFor(() => expect(result.current.state.status).toBe("ready"))
    expect(history).toHaveBeenLastCalledWith(7, cursor(6))
  })
})
