import { renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { toast } from "sonner"
import { beforeEach, expect, it, vi } from "vitest"

import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import {
  resetSourceRefusalsForTest,
  useSourceRefusalsStore,
} from "@/stores/source-refusals-store"

import { useSourceRefusal } from "./use-source-refusal"

vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({
    kinds: testKinds(testSource("codex"), testSource("codex@work", "Work")),
  }),
}))

function told(error: unknown) {
  const { result } = renderHook(() => useSourceRefusal(), {
    wrapper: ({ children }: { children: ReactNode }) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {children}
      </NextIntlClientProvider>
    ),
  })
  return result.current(error, 5)
}

beforeEach(() => {
  vi.clearAllMocks()
  resetSourceRefusalsForTest()
})

it("tells of a switch that didn't work", () => {
  const params = { to: "codex@work", message: "it didn't start" }
  expect(told({ code: "source_not_switched", params })).toBe(true)
  expect(toast.error).toHaveBeenCalledWith("Couldn't switch to Work", {
    description: "it didn't start",
  })
})

it("says nothing of a message the user is asked about", () => {
  const params = { to: "codex@work", message: "not agreed", why: "mode" }
  expect(told({ code: "source_not_switched", params })).toBe(true)
  expect(toast.error).not.toHaveBeenCalled()
})

it("leaves the others to what is said over the composer", () => {
  expect(told({ code: "source_gone", params: { because: "removed" } })).toBe(
    true
  )
  expect(toast.error).not.toHaveBeenCalled()
})

it("keeps that nothing could be picked for the conversation", () => {
  const params = { candidates: ["codex@work"] }
  expect(told({ code: "source_ask", params })).toBe(true)
  expect(useSourceRefusalsStore.getState().refused[5]).toEqual({
    code: "source_ask",
    candidates: ["codex@work"],
  })
})

it("isn't about anything else", () => {
  expect(told(new Error("offline"))).toBe(false)
  expect(toast.error).not.toHaveBeenCalled()
})
