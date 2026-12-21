import { renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const push = vi.hoisted(() => vi.fn())
vi.mock("next/navigation", () => ({
  useRouter: () => ({ push }),
}))

import {
  SRN_ACCOUNT_SETTINGS_HREF,
  useSettingsNavigate,
} from "./settings-navigation"
import {
  setMobileSettingsOpener,
  type MobileSettingsTarget,
} from "@/lib/mobile-settings-opener"

let unregister: (() => void) | null = null

beforeEach(() => {
  push.mockClear()
  window.history.replaceState(null, "", "/settings/remote-access")
})

afterEach(() => {
  unregister?.()
  unregister = null
})

/**
 * A Remote access row leading to another Settings page ("Manage in System
 * settings"). In the Settings window it goes there the way the nav does; in
 * the phone UI the page is a screen of the Settings tab, opened in place —
 * never `/settings/...` with `/mobile`'s query stuck on.
 */
describe("useSettingsNavigate", () => {
  it("goes to the page in the Settings window, keeping the query", () => {
    window.history.replaceState(
      null,
      "",
      "/settings/remote-access?remoteConnectionId=7"
    )
    const { result } = renderHook(() => useSettingsNavigate())
    result.current(SRN_ACCOUNT_SETTINGS_HREF)
    expect(push).toHaveBeenCalledWith("/settings/system?remoteConnectionId=7")
  })

  it("opens the page in the phone's Settings tab when the phone UI is here", () => {
    const opened: MobileSettingsTarget[] = []
    unregister = setMobileSettingsOpener((target) => opened.push(target))
    window.history.replaceState(null, "", "/mobile?tab=settings&v=settings")

    const { result } = renderHook(() => useSettingsNavigate())
    result.current(SRN_ACCOUNT_SETTINGS_HREF)

    expect(opened).toEqual([{ section: "system" }])
    expect(push).not.toHaveBeenCalled()
  })

  it("names whichever page the href is, and none for a path that is not one", () => {
    const opened: MobileSettingsTarget[] = []
    unregister = setMobileSettingsOpener((target) => opened.push(target))

    const { result } = renderHook(() => useSettingsNavigate())
    result.current("/settings/logs")
    result.current("/settings/appearance?x=1")
    result.current("/somewhere-else")

    expect(opened).toEqual([
      { section: "logs" },
      { section: "appearance" },
      { section: null },
    ])
    expect(push).not.toHaveBeenCalled()
  })
})
