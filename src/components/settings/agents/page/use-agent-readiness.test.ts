import { renderHook, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"

import { ready } from "@/components/settings/agents/sources/test-fixtures"
import { listAgentReadiness } from "@/lib/api/agent-readiness"
import { resetBackendScopedStores } from "@/stores/backend-scoped-store-reset"

import { useAgentReadiness } from "./use-agent-readiness"

vi.mock("@/lib/api/agent-readiness", () => ({
  applyReadinessFix: vi.fn(),
  cancelAgentInstall: vi.fn(),
  listAgentReadiness: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  subscribeAgentReadiness: vi.fn(() => () => {}),
}))

vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  onTransportReconnect: () => null,
}))

beforeEach(resetBackendScopedStores)

it("starts from what the window knew last, until the list has come", async () => {
  vi.mocked(listAgentReadiness).mockResolvedValueOnce([ready("codex")])
  const first = renderHook(() => useAgentReadiness())
  expect(first.result.current.snapshots).toEqual([])
  await waitFor(() => expect(first.result.current.loaded).toBe(true))
  first.unmount()

  let answer: (list: ReturnType<typeof ready>[]) => void = () => {}
  vi.mocked(listAgentReadiness).mockReturnValueOnce(
    new Promise((resolve) => {
      answer = resolve
    })
  )
  const next = renderHook(() => useAgentReadiness())
  expect(next.result.current.snapshots).toEqual([ready("codex")])
  expect(next.result.current.loaded).toBe(false)
  const signedOut = ready("codex", { auth: "signed_out" })
  answer([signedOut])
  await waitFor(() =>
    expect(next.result.current.snapshots).toEqual([signedOut])
  )
  next.unmount()

  // Another backend's agents are not this one's.
  resetBackendScopedStores()
  vi.mocked(listAgentReadiness).mockResolvedValueOnce([])
  const other = renderHook(() => useAgentReadiness())
  expect(other.result.current.snapshots).toEqual([])
})
