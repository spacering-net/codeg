import { act, renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { toast } from "sonner"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  acpClearBinaryCache,
  acpDetectAgentLocalVersion,
  acpDownloadAgentBinary,
  acpInstallUvTool,
  acpPrepareNpxAgent,
  acpUninstallAgent,
  acpUpdateSystemAgent,
} from "@/lib/api"
import type { AcpAgentInfo } from "@/lib/types"

import type { RunningActionKind } from "./checks"
import { agentInfo } from "./test-fixtures"
import { uninstallKind, upgradeKind, useInstaller } from "./use-installer"

vi.mock("@/lib/api", () => ({
  acpClearBinaryCache: vi.fn(async () => {}),
  acpDetectAgentLocalVersion: vi.fn(),
  acpDownloadAgentBinary: vi.fn(async () => {}),
  acpInstallUvTool: vi.fn(async () => {}),
  acpPrepareNpxAgent: vi.fn(),
  acpUninstallAgent: vi.fn(async () => {}),
  acpUpdateSystemAgent: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: vi.fn(), success: vi.fn() } }))

const NPX = agentInfo({ name: "Gemini CLI", registry_version: "1.1.0" })
const BINARY = agentInfo({
  agent_type: "antigravity",
  name: "Google Antigravity",
  distribution_type: "binary",
  registry_version: "1.1.0",
})
const SYSTEM = agentInfo({
  agent_type: "cursor",
  name: "Cursor",
  distribution_type: "system",
})

function wrapper({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {children}
    </NextIntlClientProvider>
  )
}

function start() {
  const update = vi.fn()
  const onDone = vi.fn(async () => {})
  const follow = vi.fn(async () => {})
  const { result } = renderHook(
    () => useInstaller({ follow, update, onDone }),
    { wrapper }
  )
  const run = (
    agent: AcpAgentInfo,
    kind: RunningActionKind,
    version?: string
  ) => act(() => result.current.run(agent, kind, version))
  return { result, follow, update, onDone, run }
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(acpPrepareNpxAgent).mockResolvedValue("1.1.0")
  vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue("1.1.0")
})

describe("what an agent's package can be asked", () => {
  it("goes by who put it there", () => {
    expect(upgradeKind(NPX)).toBe("upgrade_npx")
    expect(upgradeKind(BINARY)).toBe("upgrade_binary")
    expect(uninstallKind(NPX)).toBe("uninstall_npx")
    expect(uninstallKind(BINARY)).toBe("uninstall_binary")
    // The user's own program is theirs to remove.
    expect(uninstallKind(SYSTEM)).toBeNull()
  })
})

describe("useInstaller", () => {
  it("installs the recommended version, and starts afresh on an upgrade", async () => {
    const { run, follow, update, onDone } = start()
    await run(NPX, "install_npx")
    expect(acpPrepareNpxAgent).toHaveBeenLastCalledWith(
      "gemini",
      "1.1.0",
      expect.any(String),
      false,
      null
    )
    // What it prints is that agent's.
    expect(follow).toHaveBeenCalledWith(
      vi.mocked(acpPrepareNpxAgent).mock.lastCall?.[2],
      "gemini"
    )
    expect(onDone).toHaveBeenCalledWith("gemini")
    expect(update).toHaveBeenCalledWith("gemini", {
      installed_version: "1.1.0",
    })

    await run(NPX, "upgrade_npx")
    expect(vi.mocked(acpPrepareNpxAgent).mock.lastCall?.[3]).toBe(true)
  })

  it.each(["custom_install", "upgrade_latest"] as const)(
    "takes the version asked for (%s)",
    async (kind) => {
      const { run } = start()
      await run(NPX, kind, "1.2.0")
      expect(acpPrepareNpxAgent).toHaveBeenCalledWith(
        "gemini",
        "1.1.0",
        expect.any(String),
        true,
        "1.2.0"
      )

      // Without the download there was: it would be used instead.
      await run(BINARY, kind, "1.2.0")
      expect(acpClearBinaryCache).toHaveBeenCalledWith("antigravity")
      expect(acpDownloadAgentBinary).toHaveBeenCalledWith(
        "antigravity",
        expect.any(String),
        "1.2.0"
      )
    }
  )

  it("downloads a missing program without clearing anything", async () => {
    const { run, update } = start()
    await run(BINARY, "download_binary")
    expect(acpClearBinaryCache).not.toHaveBeenCalled()
    expect(acpDownloadAgentBinary).toHaveBeenCalledWith(
      "antigravity",
      expect.any(String),
      null
    )
    // The download doesn't say which version it is.
    expect(update).toHaveBeenCalledWith("antigravity", {
      installed_version: "1.1.0",
    })
  })

  it("removes one", async () => {
    const { run, update } = start()
    await run(NPX, "uninstall_npx")
    expect(acpUninstallAgent).toHaveBeenCalledWith("gemini", expect.any(String))
    expect(update).toHaveBeenCalledWith("gemini", { installed_version: null })
  })

  it("says when the agent's own updater found nothing newer", async () => {
    vi.mocked(acpUpdateSystemAgent).mockResolvedValue("1.0.0")
    const { run } = start()
    await run(SYSTEM, "upgrade_system")
    expect(vi.mocked(toast.success).mock.calls[0][0]).toContain("1.0.0")

    vi.mocked(acpUpdateSystemAgent).mockResolvedValue("1.0.1")
    await run(SYSTEM, "upgrade_system")
    expect(toast.success).toHaveBeenLastCalledWith(expect.any(String), {
      description: expect.stringContaining("1.0.1"),
    })
  })

  it("leaves the agent's version alone when it installs uv for it", async () => {
    const { run, update, onDone } = start()
    await run(NPX, "install_uv")
    expect(acpInstallUvTool).toHaveBeenCalled()
    expect(onDone).toHaveBeenCalledWith("gemini")
    expect(update).not.toHaveBeenCalled()
  })

  it("shows no failure for an install the user stopped", async () => {
    vi.mocked(acpPrepareNpxAgent).mockRejectedValue(
      new Error("ACP protocol error: the install was cancelled")
    )
    const { run, result } = start()
    await run(NPX, "install_npx")
    expect(toast.error).not.toHaveBeenCalled()
    expect(result.current.running).toBeNull()
  })

  it("says why one failed, and looks at what is left", async () => {
    vi.mocked(acpPrepareNpxAgent).mockRejectedValue(new Error("no space left"))
    vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue(null)
    const { run, update, onDone } = start()
    await run(NPX, "upgrade_npx")
    expect(toast.error).toHaveBeenCalledWith(
      expect.stringContaining("Gemini CLI"),
      { description: "no space left" }
    )
    expect(update).toHaveBeenCalledWith("gemini", { installed_version: null })
    expect(onDone).toHaveBeenCalledWith("gemini")
  })

  it("takes one action at a time", async () => {
    let finish!: (version: string) => void
    vi.mocked(acpPrepareNpxAgent).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve
      })
    )
    const { result } = start()
    let first!: Promise<void>
    await act(async () => {
      first = result.current.run(NPX, "install_npx")
      await result.current.run(BINARY, "download_binary")
    })
    expect(acpDownloadAgentBinary).not.toHaveBeenCalled()
    expect(result.current.running).toEqual({
      agentType: "gemini",
      kind: "install_npx",
    })
    await act(async () => {
      finish("1.1.0")
      await first
    })
    expect(result.current.running).toBeNull()
  })
})
