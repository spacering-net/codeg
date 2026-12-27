import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  openUrl: vi.fn<(url: string) => Promise<void>>(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))
vi.mock("@/lib/platform", () => ({ openUrl: mocks.openUrl }))

import { applyReadinessFix, upgradeAgents } from "./agent-readiness"

const NODE_PAGE = "https://nodejs.org/en/download"
const NEEDS_NODE = {
  code: "dependency_missing",
  message: `Codeg doesn't install Node.js; install it from ${NODE_PAGE}`,
  detail: NODE_PAGE,
}

beforeEach(() => {
  vi.resetAllMocks()
  mocks.openUrl.mockResolvedValue(undefined)
})

describe("upgradeAgents", () => {
  it("asks for all of them at once", async () => {
    mocks.call.mockResolvedValue(null)
    await upgradeAgents(["gemini", "grok"])
    expect(mocks.call).toHaveBeenCalledWith("agent_readiness_upgrade", {
      agents: ["gemini", "grok"],
    })
  })
})

describe("applyReadinessFix", () => {
  it("answers the snapshot the backend does", async () => {
    const snapshot = { instance: "codex" }
    mocks.call.mockResolvedValue(snapshot)
    expect(await applyReadinessFix("codex", "install")).toBe(snapshot)
    expect(mocks.call).toHaveBeenCalledWith("agent_readiness_apply_fix", {
      instance: "codex",
      fix: "install",
    })
    expect(mocks.openUrl).not.toHaveBeenCalled()
  })

  it("opens the page of a runtime Codeg doesn't install", async () => {
    mocks.call.mockRejectedValue(NEEDS_NODE)
    expect(await applyReadinessFix("pi", "install_runtime")).toBeNull()
    expect(mocks.openUrl).toHaveBeenCalledWith(NODE_PAGE)
  })

  it("names the page when it can't be opened", async () => {
    mocks.call.mockRejectedValue(NEEDS_NODE)
    mocks.openUrl.mockRejectedValue(new Error("no browser"))
    await expect(applyReadinessFix("pi", "install_runtime")).rejects.toThrow(
      NEEDS_NODE.message
    )
  })

  it("passes any other failure on", async () => {
    const failure = { code: "not_found", message: "there is no agent" }
    mocks.call.mockRejectedValue(failure)
    await expect(applyReadinessFix("pi", "install_runtime")).rejects.toBe(
      failure
    )
    expect(mocks.openUrl).not.toHaveBeenCalled()
  })
})
