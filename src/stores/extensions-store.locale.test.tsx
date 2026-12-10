import { act, renderHook, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  primeExtensionsEnabled,
  resetExtensionsEnabled,
} from "@/lib/extensions/experimental"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"

import { useReportShownLocale } from "./extensions-store"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
  resetExtensionsEnabled()
  backend.answer("extensions_set_shown_locale", null)
})

afterEach(() => {
  resetExtensionsEnabled()
  backend.reset()
})

function wrapperFor(locale: "zh-CN" | "ja") {
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <NextIntlClientProvider locale={locale} messages={{}}>
        {children}
      </NextIntlClientProvider>
    )
  }
}

describe("extensions store: the shown language", () => {
  it("says nothing while the switch is off, and tells it on turning it on", async () => {
    backend.answer("get_experimental_settings", { extensions: false })
    act(() => primeExtensionsEnabled(false))
    renderHook(() => useReportShownLocale(), { wrapper: wrapperFor("ja") })
    await act(async () => {
      for (let i = 0; i < 6; i += 1) await Promise.resolve()
    })
    act(() => backend.reconnect())
    await act(async () => {
      for (let i = 0; i < 6; i += 1) await Promise.resolve()
    })
    expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(0)

    backend.answer("get_experimental_settings", { extensions: true })
    act(() => primeExtensionsEnabled(true))
    await waitFor(() =>
      expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_set_shown_locale")?.args).toEqual({
      locale: "ja",
    })
  })

  it("tells the backend the language the window shows, and each change", async () => {
    backend.answer("get_experimental_settings", { extensions: true })
    act(() => primeExtensionsEnabled(true))
    let locale: "zh-CN" | "ja" = "zh-CN"
    const wrapper = ({ children }: { children: ReactNode }) => (
      <NextIntlClientProvider locale={locale} messages={{}}>
        {children}
      </NextIntlClientProvider>
    )
    const { rerender } = renderHook(() => useReportShownLocale(), { wrapper })
    await waitFor(() =>
      expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_set_shown_locale")?.args).toEqual({
      locale: "zh-CN",
    })

    // The same language again: nothing new to tell.
    rerender()
    expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(1)

    // A reconnect (a restarted server knows no language): said again.
    act(() => backend.reconnect())
    await waitFor(() =>
      expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(2)
    )

    locale = "ja"
    rerender()
    await waitFor(() =>
      expect(backend.callsTo("extensions_set_shown_locale")).toHaveLength(3)
    )
    expect(backend.lastCall("extensions_set_shown_locale")?.args).toEqual({
      locale: "ja",
    })
  })
})
