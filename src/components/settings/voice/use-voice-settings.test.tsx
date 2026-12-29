import { act, renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const store = vi.hoisted(() => ({
  settings: null as unknown,
  saveVoiceSettings: vi.fn(),
}))
vi.mock("@/lib/voice/store", () => ({
  useVoiceStore: { getState: () => ({ settings: store.settings }) },
  saveVoiceSettings: store.saveVoiceSettings,
}))
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

import enMessages from "@/i18n/messages/en.json"
import type { VoiceSettings } from "@/lib/voice/types"

import {
  updateVoiceSettings,
  useSaveVoiceChange,
  useTextDraft,
} from "./use-voice-settings"

const wrapper = ({ children }: { children: ReactNode }) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    {children}
  </NextIntlClientProvider>
)

beforeEach(() => {
  vi.clearAllMocks()
  store.settings = { language: null, removeFillers: true }
  store.saveVoiceSettings.mockImplementation(async (next: unknown) => {
    await Promise.resolve()
    store.settings = next
    return next
  })
})

describe("updateVoiceSettings", () => {
  it("makes each change to what the one before it left", async () => {
    await Promise.all([
      updateVoiceSettings((s) => ({ ...s, language: "zh" })),
      updateVoiceSettings((s) => ({ ...s, removeFillers: false })),
    ])
    expect(store.settings).toEqual({ language: "zh", removeFillers: false })
  })

  it("goes on after a change that failed", async () => {
    store.saveVoiceSettings.mockRejectedValueOnce(new Error("disk"))
    const failed = updateVoiceSettings((s) => ({ ...s, language: "de" }))
    const next = updateVoiceSettings((s) => ({ ...s, removeFillers: false }))
    await expect(failed).rejects.toThrow("disk")
    await next
    expect(store.settings).toEqual({ language: null, removeFillers: false })
  })
})

describe("useSaveVoiceChange", () => {
  it("tells of a failure", async () => {
    store.saveVoiceSettings.mockRejectedValueOnce(new Error("disk"))
    const { result } = renderHook(() => useSaveVoiceChange(), { wrapper })
    const same = (s: VoiceSettings) => s
    await expect(result.current(same)).resolves.toBe(false)
    expect(toast.error).toHaveBeenCalledWith(
      "Could not save the voice settings.",
      { description: "disk" }
    )
    await expect(result.current(same)).resolves.toBe(true)
  })
})

describe("useTextDraft", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  const mount = (
    save: (text: string) => Promise<boolean>,
    keepDraft?: (text: string) => boolean
  ) =>
    renderHook(({ saved }) => useTextDraft({ saved, save, keepDraft }), {
      initialProps: { saved: "old" },
    })

  it("saves once, a while after the last key", async () => {
    const save = vi.fn(async () => true)
    const { result } = mount(save)
    act(() => result.current.onChange("n"))
    act(() => result.current.onChange("new "))
    expect(result.current.value).toBe("new ")
    expect(save).not.toHaveBeenCalled()
    await act(() => vi.advanceTimersByTimeAsync(1000))
    expect(save).toHaveBeenCalledExactlyOnceWith("new ")
    // Still being typed: not replaced by what was stored of it.
    expect(result.current.value).toBe("new ")
  })

  it("saves when it is left, and shows what was stored then", async () => {
    const save = vi.fn(async () => true)
    const { result, rerender } = mount(save)
    act(() => result.current.onChange(" new "))
    await act(async () => result.current.onBlur())
    expect(save).toHaveBeenCalledExactlyOnceWith(" new ")
    rerender({ saved: "new" })
    expect(result.current.value).toBe("new")
  })

  it("saves when it goes away", () => {
    const save = vi.fn(async () => true)
    const { result, unmount } = mount(save)
    act(() => result.current.onChange("new"))
    unmount()
    expect(save).toHaveBeenCalledExactlyOnceWith("new")
  })

  it("keeps a text that was not stored, and tries again", async () => {
    const save = vi.fn(async () => true).mockResolvedValueOnce(false)
    const { result } = mount(save)
    act(() => result.current.onChange("new"))
    await act(async () => result.current.onBlur())
    expect(result.current.value).toBe("new")
    await act(async () => result.current.onBlur())
    expect(save).toHaveBeenCalledTimes(2)
    expect(result.current.value).toBe("old")
  })

  it("does not bring a text back that a newer one replaced", async () => {
    let failFirst = () => {}
    const save = vi
      .fn<(text: string) => Promise<boolean>>(async () => true)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          failFirst = () => resolve(false)
        })
      )
    const { result, unmount } = mount(save)
    act(() => result.current.onChange("first"))
    await act(() => vi.advanceTimersByTimeAsync(1000))
    act(() => result.current.onChange("second"))
    await act(async () => result.current.onBlur())
    await act(async () => failFirst())
    unmount()
    expect(save.mock.calls).toEqual([["first"], ["second"]])
  })

  it("keeps a text the field wants to be seen", async () => {
    const { result } = mount(
      async () => true,
      (text) => text.includes("!")
    )
    act(() => result.current.onChange("too long!"))
    await act(async () => result.current.onBlur())
    expect(result.current.value).toBe("too long!")
  })
})
