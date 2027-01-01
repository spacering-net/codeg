import { act, renderHook, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { AgentRequest } from "@/lib/agent-contract"

const backend = vi.hoisted(() => ({
  open: [] as unknown[],
  list: vi.fn(),
  respond: vi.fn(),
  changed: new Set<(payload: { root_id: number }) => void>(),
}))

vi.mock("@/lib/api/transcript", () => ({
  listPendingQuestions: backend.list,
  respondToRequest: backend.respond,
}))
vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  subscribe: async (
    _event: string,
    cb: (payload: { root_id: number }) => void
  ) => {
    backend.changed.add(cb)
    return () => backend.changed.delete(cb)
  },
  onTransportReconnect: () => null,
}))

import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

import { answerRequest, useOpenRequests } from "./connection-blocking-prompts"

const ROW = 7
const question = (id: string): AgentRequest => ({
  request_id: id,
  response_route: "message",
  outlives_turn: true,
  type: "question",
  questions: [],
})
const answer = { type: "answers" as const, answers: [] }

/** What the conversation's connection shows; `null`: it has none. */
function connectionShows(requests: AgentRequest[] | null) {
  const session = {
    dbConversationId: ROW,
    transcript: requests && { openRequests: requests },
  }
  useConversationRuntimeStore.setState({
    byConversationId: new Map([[ROW, session]]),
  } as never)
}

const ids = (requests: AgentRequest[]) => requests.map((r) => r.request_id)

describe("useOpenRequests", () => {
  beforeEach(() => {
    backend.changed.clear()
    backend.open = []
    backend.list.mockReset()
    backend.list.mockImplementation(async () => backend.open)
    backend.respond.mockReset()
    connectionShows(null)
  })

  it("has the kept questions while the conversation has no connection", async () => {
    backend.open = [question("cq-1")]
    const { result } = renderHook(() => useOpenRequests(ROW))
    await waitFor(() => expect(ids(result.current)).toEqual(["cq-1"]))
    expect(backend.list).toHaveBeenCalledWith(ROW)

    // Its connection shows it: once, not twice.
    act(() => connectionShows([question("cq-1"), question("own")]))
    expect(ids(result.current)).toEqual(["cq-1", "own"])
    await waitFor(() => expect(backend.list).toHaveBeenCalledTimes(2))
    expect(ids(result.current)).toEqual(["cq-1", "own"])

    // The connection goes, and the question stays.
    act(() => connectionShows(null))
    await waitFor(() => expect(ids(result.current)).toEqual(["cq-1"]))
  })

  it("doesn't bring back a question that was answered on the connection", async () => {
    backend.open = [question("cq-1")]
    connectionShows([question("cq-1")])
    const { result } = renderHook(() => useOpenRequests(ROW))
    await waitFor(() => expect(backend.list).toHaveBeenCalledTimes(1))
    backend.open = []
    act(() => connectionShows([]))
    expect(result.current).toEqual([])
    await waitFor(() => expect(backend.list).toHaveBeenCalledTimes(2))
    expect(result.current).toEqual([])
  })

  it("drops a question settled elsewhere that its connection still shows", async () => {
    backend.open = [question("cq-1")]
    connectionShows([question("cq-1"), question("own")])
    const { result } = renderHook(() => useOpenRequests(ROW))
    await waitFor(() => expect(backend.changed.size).toBe(1))
    expect(ids(result.current)).toEqual(["cq-1", "own"])

    // Not on the word of a read that failed.
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    backend.list.mockRejectedValueOnce(new Error("offline"))
    backend.open = []
    const changed = () =>
      act(async () => backend.changed.forEach((tell) => tell({ root_id: ROW })))
    await changed()
    expect(ids(result.current)).toEqual(["cq-1", "own"])
    await changed()
    await waitFor(() => expect(ids(result.current)).toEqual(["own"]))
    warn.mockRestore()
  })

  it("reads again when something changed in the conversation", async () => {
    const { result } = renderHook(() => useOpenRequests(ROW))
    await waitFor(() => expect(backend.changed.size).toBe(1))
    backend.open = [question("cq-1")]
    act(() => backend.changed.forEach((tell) => tell({ root_id: 8 })))
    expect(backend.list).toHaveBeenCalledTimes(1)
    act(() => backend.changed.forEach((tell) => tell({ root_id: ROW })))
    await waitFor(() => expect(ids(result.current)).toEqual(["cq-1"]))
  })

  it("answers a kept question without a connection, and reads what is left", async () => {
    backend.open = [question("cq-1")]
    const { result } = renderHook(() => useOpenRequests(ROW))
    await waitFor(() => expect(ids(result.current)).toEqual(["cq-1"]))
    // Somebody else was first.
    backend.respond.mockImplementation(async () => {
      backend.open = []
      return "already_resolved"
    })
    await act(async () => {
      await answerRequest(null, question("cq-1"), answer)
    })
    expect(backend.respond).toHaveBeenCalledWith("", "cq-1", answer)
    await waitFor(() => expect(result.current).toEqual([]))
    await expect(answerRequest(null, question("own"), answer)).rejects.toThrow()
  })
})
