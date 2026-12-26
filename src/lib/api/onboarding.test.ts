import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  shellCall: vi.fn(),
  desktop: false,
  remoteId: null as number | null,
  openAppPath: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
  getShellTransport: () => ({ call: mocks.shellCall }),
  getActiveRemoteConnectionId: () => mocks.remoteId,
  isDesktop: () => mocks.desktop,
}))
vi.mock("@/lib/i18n", () => ({ getCurrentEffectiveAppLocale: () => "en" }))
vi.mock("@/lib/relay/open-app-path", () => ({
  openAppPath: mocks.openAppPath,
}))

import {
  finishOnboarding,
  getOnboardingState,
  getUpgradedAgents,
  openWelcomePage,
  setOnboardingStep,
  shouldOfferAgentGuide,
} from "./onboarding"

describe("onboarding api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
    mocks.shellCall.mockReset()
    mocks.openAppPath.mockReset()
    mocks.desktop = false
    mocks.remoteId = null
  })

  it("reads the state", async () => {
    mocks.call.mockResolvedValue({ step: "welcome" })
    await expect(getOnboardingState()).resolves.toEqual({ step: "welcome" })
    expect(mocks.call).toHaveBeenCalledWith("onboarding_state")
  })

  it("saves the step by name", async () => {
    mocks.call.mockResolvedValue({ step: "history" })
    await expect(setOnboardingStep("history")).resolves.toEqual({
      step: "history",
    })
    expect(mocks.call).toHaveBeenCalledWith("onboarding_set_step", {
      step: "history",
    })
  })

  it("finishes", async () => {
    mocks.call.mockResolvedValue({ done: true, step: "done" })
    await expect(finishOnboarding()).resolves.toEqual({
      done: true,
      step: "done",
    })
    expect(mocks.call).toHaveBeenCalledWith("onboarding_finish")
  })

  it("asks whether to offer the agent guide", async () => {
    mocks.call.mockResolvedValue(true)
    await expect(shouldOfferAgentGuide()).resolves.toBe(true)
    expect(mocks.call).toHaveBeenCalledWith("onboarding_should_offer_guide")
  })

  it("reads the agents of an upgraded install", async () => {
    mocks.call.mockResolvedValue(["codex"])
    await expect(getUpgradedAgents()).resolves.toEqual(["codex"])
    expect(mocks.call).toHaveBeenCalledWith("onboarding_upgraded_agents")
  })

  it("opens the welcome page in a tab on the web", async () => {
    await openWelcomePage({ section: "agents" })
    await openWelcomePage({ agent: "codex@work" })
    expect(mocks.openAppPath.mock.calls).toEqual([
      ["/welcome?section=agents", "welcome"],
      ["/welcome?agent=codex%40work", "welcome"],
    ])
    expect(mocks.shellCall).not.toHaveBeenCalled()
  })

  it("opens it in a window of its own on the desktop", async () => {
    mocks.desktop = true
    mocks.remoteId = 3
    await openWelcomePage({ agent: "codex@work" })
    // Asked of this computer, not of the remote one the window shows.
    expect(mocks.shellCall).toHaveBeenCalledWith("open_welcome_window", {
      agent: "codex@work",
      locale: "en",
      remoteConnectionId: 3,
    })
    expect(mocks.call).not.toHaveBeenCalled()
    expect(mocks.openAppPath).not.toHaveBeenCalled()
  })
})
