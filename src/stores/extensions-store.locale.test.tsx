import { act, renderHook, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"

import { useReportShownLocale } from "./extensions-store"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
})

afterEach(() => {
  backend.reset()
})

describe("extensions store: the shown language", () => {
  it("tells the backend the language the window shows, and each change", async () => {
    backend.answer("extensions_set_shown_locale", null)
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
