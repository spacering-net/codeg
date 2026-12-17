import { renderHook, waitFor } from "@testing-library/react"
import { afterEach, describe, expect, it } from "vitest"

import { withShellLanguage } from "@/components/remote-access/connect-device-dialog"

import { SHELL_FEATURE_LOCALE } from "./embedded"
import { enterRelayShell, FakeShellLink, leaveRelayShell } from "./testing"
import { useRelayShellLocale } from "./use-relay-shell-bridge"

afterEach(() => leaveRelayShell())

describe("useRelayShellLocale", () => {
  it("tells a Shell that takes it the app's language, and each change", async () => {
    const link = new FakeShellLink()
    link.features.add(SHELL_FEATURE_LOCALE)
    enterRelayShell(link)
    const { rerender } = renderHook(
      ({ locale }) => useRelayShellLocale(locale),
      { initialProps: { locale: "zh-CN" } }
    )
    await waitFor(() =>
      expect(link.posted("locale")).toEqual([
        { type: "locale", locale: "zh-CN" },
      ])
    )
    rerender({ locale: "ja" })
    await waitFor(() => expect(link.posted("locale")).toHaveLength(2))
    expect(link.posted("locale")[1]).toEqual({ type: "locale", locale: "ja" })
  })

  it("says nothing to a Shell that does not take it", async () => {
    const link = new FakeShellLink()
    enterRelayShell(link)
    renderHook(() => useRelayShellLocale("en"))
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(link.sent).toEqual([])
  })
})

describe("withShellLanguage", () => {
  it("names the language before the pairing fragment", () => {
    expect(withShellLanguage("https://a.example/#pair=x", "zh-CN")).toBe(
      "https://a.example/?hl=zh-CN#pair=x"
    )
    expect(withShellLanguage("https://a.example/?hl=en#pair=x", "ja")).toBe(
      "https://a.example/?hl=en#pair=x"
    )
    expect(withShellLanguage("not a link", "ja")).toBe("not a link")
  })
})
