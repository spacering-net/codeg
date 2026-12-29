import { beforeEach, describe, expect, it, vi } from "vitest"
import {
  acpDownloadAgentBinary,
  acpInstallUvTool,
  acpPrepareNpxAgent,
  acpUninstallAgent,
  acpUpdateSystemAgent,
} from "./api"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
  isDesktop: () => false,
}))

// Over the web a call is given up after a minute, in a remote window after
// half of one, unless it says otherwise.
describe("an agent's install over the web", () => {
  beforeEach(() => call.mockReset().mockResolvedValue(null))

  it.each([
    ["a download", () => acpDownloadAgentBinary("cursor", "task", "1.2.0")],
    [
      "an npm package",
      () => acpPrepareNpxAgent("gemini", "1.1.0", "task", true, "1.2.0"),
    ],
    ["uv", () => acpInstallUvTool("task")],
    ["an agent's own updater", () => acpUpdateSystemAgent("kiro", "task")],
    ["a removal", () => acpUninstallAgent("gemini", "task")],
  ])("waits for %s", async (_, start) => {
    await start()
    expect(call.mock.lastCall?.[2]?.timeoutMs).toBeGreaterThanOrEqual(600_000)
  })
})
