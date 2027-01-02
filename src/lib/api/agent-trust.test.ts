import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))

import type { TrustRecord } from "@/lib/agent-contract"

import { listTrustRecords, revokeTrustRecord } from "./agent-trust"

const record: TrustRecord = {
  path: "/fixture/ws",
  subject: "workspace_trust",
  value: "trusted",
}

describe("agent trust api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
  })

  it("lists an instance's saved entries", async () => {
    mocks.call.mockResolvedValue([record])
    await expect(listTrustRecords("codex@work")).resolves.toEqual([record])
    expect(mocks.call).toHaveBeenCalledWith("agent_trust_list", {
      instance: "codex@work",
    })
  })

  it("sends the entry back as listed, with time for the CLI to start", async () => {
    mocks.call.mockResolvedValue(null)
    await expect(revokeTrustRecord("codex", record)).resolves.toBeUndefined()
    expect(mocks.call).toHaveBeenCalledWith(
      "agent_trust_revoke",
      { instance: "codex", record },
      { timeoutMs: 120_000 }
    )
  })
})
