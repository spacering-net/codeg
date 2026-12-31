import { renderHook, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"

import { useOpenAgentTab } from "./use-open-agent-tab"

const h = vi.hoisted(() => ({
  route: { openConversations: vi.fn() },
  open: vi.fn(),
  failed: vi.fn(),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => h.route,
}))
vi.mock("@/components/extensions/open-target", () => ({
  openConversationById: h.open,
}))
vi.mock("sonner", () => ({ toast: { error: h.failed } }))

beforeEach(() => vi.clearAllMocks())

it("opens the conversation as a tab, and then goes on", async () => {
  h.open.mockResolvedValue(undefined)
  const then = vi.fn()
  renderHook(() => useOpenAgentTab()).result.current(7, then)
  await waitFor(() => expect(then).toHaveBeenCalledOnce())
  expect(h.open).toHaveBeenCalledExactlyOnceWith(h.route, 7)
})

it("says why it couldn't, and leaves things as they are", async () => {
  h.open.mockRejectedValue(new Error("no conversation #7"))
  const then = vi.fn()
  renderHook(() => useOpenAgentTab()).result.current(7, then)
  await waitFor(() =>
    expect(h.failed).toHaveBeenCalledExactlyOnceWith("no conversation #7")
  )
  expect(then).not.toHaveBeenCalled()
})
