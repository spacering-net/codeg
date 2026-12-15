// App pages that open in a tab of their own open in the Shell's frame inside
// the relay Shell, and as before everywhere else.

import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
  type MockInstance,
} from "vitest"

const transportCall = vi.hoisted(() => vi.fn())
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: transportCall }),
  getShellTransport: () => ({ call: transportCall }),
  getServerBaseUrl: () => window.location.origin,
  isDesktop: () => false,
  isRemoteDesktopMode: () => false,
  getActiveRemoteConnectionId: () => null,
  notifyRemoteDesktopUnauthorized: vi.fn(),
}))

import { openProjectBootWindow, openSettingsWindow } from "@/lib/api"
import { openPersonalAgentPage } from "@/lib/personal-agent-open"

import { appNavigation, isAppPath, openAppPath } from "./open-app-path"
import { enterRelayShell, leaveRelayShell } from "./testing"

let assign: MockInstance<(url: string) => void>
let open: Mock

beforeEach(() => {
  assign = vi.spyOn(appNavigation, "assign").mockImplementation(() => {})
  open = vi.fn(() => null)
  vi.stubGlobal("open", open)
  transportCall.mockReset()
})

afterEach(() => {
  leaveRelayShell()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe("isAppPath", () => {
  it("is this origin's paths and addresses only", () => {
    expect(isAppPath("/settings/general")).toBe(true)
    expect(isAppPath(`${window.location.origin}/workspace?pa=x`)).toBe(true)
    expect(isAppPath("https://github.com/x/y/pull/1")).toBe(false)
    expect(isAppPath("mailto:someone@example.com")).toBe(false)
  })
})

describe("openAppPath", () => {
  it("opens a tab outside the Shell", () => {
    openAppPath("/project-boot", "project-boot")
    expect(open).toHaveBeenCalledWith(
      "/project-boot",
      "project-boot",
      undefined
    )
    expect(assign).not.toHaveBeenCalled()
  })

  it("navigates the frame inside the Shell", () => {
    enterRelayShell(null)
    expect(openAppPath("/project-boot", "project-boot")).toBeNull()
    expect(assign).toHaveBeenCalledWith("/project-boot")
    expect(open).not.toHaveBeenCalled()
  })

  it("still opens another origin's address in a new tab inside the Shell", () => {
    enterRelayShell(null)
    openAppPath("https://github.com/x/y", "_blank", "noreferrer")
    expect(open).toHaveBeenCalledWith(
      "https://github.com/x/y",
      "_blank",
      "noreferrer"
    )
    expect(assign).not.toHaveBeenCalled()
  })
})

describe("app windows inside the Shell", () => {
  beforeEach(() => {
    enterRelayShell(null)
  })

  it("opens the project launcher in the frame", async () => {
    await openProjectBootWindow()
    expect(assign).toHaveBeenCalledWith("/project-boot")
    expect(open).not.toHaveBeenCalled()
  })

  it("opens a settings window's page in the frame, with no placeholder tab", async () => {
    transportCall.mockResolvedValue({ path: "/settings/appearance" })
    await openSettingsWindow("appearance")
    expect(transportCall).toHaveBeenCalledWith(
      "open_settings_window",
      expect.objectContaining({ section: "appearance" })
    )
    expect(assign).toHaveBeenCalledWith("/settings/appearance")
    expect(open).not.toHaveBeenCalled()
  })

  it("opens the assistants page in the frame when no workspace answers", async () => {
    vi.useFakeTimers()
    try {
      const opening = openPersonalAgentPage("communication")
      await vi.runAllTimersAsync()
      await opening
    } finally {
      vi.useRealTimers()
    }
    expect(assign).toHaveBeenCalledTimes(1)
    expect(assign.mock.calls[0][0]).toMatch(/^\/workspace\?/)
    expect(open).not.toHaveBeenCalled()
  })

  it("keeps the popup path outside the Shell", async () => {
    leaveRelayShell()
    // A blocked popup: what matters is that the tab was asked for.
    await expect(openSettingsWindow("appearance")).rejects.toThrow(/Popup/)
    expect(open).toHaveBeenCalledWith("", "settings-appearance")
    expect(assign).not.toHaveBeenCalled()
  })
})
