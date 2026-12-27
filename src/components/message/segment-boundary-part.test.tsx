import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import zhMessages from "@/i18n/messages/zh-CN.json"
import type { AdaptedSegmentBoundaryPart } from "@/lib/adapters/ai-elements-adapter"
import type { KindSources } from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"

import { ModelLabelProvider } from "./model-label-context"
import { SegmentBoundaryPart } from "./segment-boundary-part"

const held = vi.hoisted(() => ({ kinds: null as KindSources[] | null }))
vi.mock("@/stores/sources-store", () => ({ useSources: () => held }))
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  openSettingsWindow: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))

const WORK = testSource("claude_code@work", "Work")
const HOME = testSource("claude_code@home", "Home")
const ZHIPU = testSource("claude_code@zhipu", "Zhipu", {
  source_type: "provider",
  provider: { id: 3, name: "Zhipu", billing: "metered" },
})

function boundary(
  over: Partial<AdaptedSegmentBoundaryPart> = {}
): AdaptedSegmentBoundaryPart {
  return {
    type: "segment-boundary",
    fromInstance: WORK.id,
    toInstance: HOME.id,
    method: "transplant",
    reason: "switched",
    because: "usage_limit",
    window: null,
    model: null,
    ...over,
  }
}

function show(
  over: Partial<AdaptedSegmentBoundaryPart> = {},
  locale: "en" | "zh-CN" = "en"
) {
  render(
    <NextIntlClientProvider
      locale={locale}
      messages={locale === "en" ? enMessages : zhMessages}
    >
      <ModelLabelProvider value={(id) => (id === "glm-5" ? "GLM-5" : null)}>
        <SegmentBoundaryPart part={boundary(over)} />
      </ModelLabelProvider>
    </NextIntlClientProvider>
  )
  return screen.getByRole("note")
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(openSettingsWindow).mockResolvedValue()
  held.kinds = [testSources("claude_code", [WORK, HOME, ZHIPU])]
})

describe("SegmentBoundaryPart", () => {
  it.each([
    ["five_hour", "Work reached its 5-hour limit"],
    ["seven_day", "Work reached its weekly limit"],
    ["weekly_model:opus", "Work reached its weekly limit"],
    ["monthly", "Work reached its monthly limit"],
    [null, "Work reached its usage limit"],
  ])("says which allowance ran out: %s", (window, why) => {
    expect(show({ window })).toHaveTextContent(
      `${why}, switched to Home · Continues the same session`
    )
  })

  it("says what else stopped it", () => {
    expect(show({ because: "signed_out" })).toHaveTextContent(
      "Work was signed out, switched to Home"
    )
  })

  it("says it of the key where there is no sign-in", () => {
    expect(
      show({ fromInstance: ZHIPU.id, because: "signed_out" })
    ).toHaveTextContent("Zhipu didn't accept its key, switched to Home")
  })

  it("gives no reason for a switch by hand", () => {
    expect(
      show({ reason: "manual", because: null, method: "fresh_with_history" })
    ).toHaveTextContent(
      /^Switched to Home · Takes the whole conversation along$/
    )
  })

  it("says that it went back", () => {
    expect(show({ reason: "went_back", because: null })).toHaveTextContent(
      "Home can be used again, switched back"
    )
  })

  it("says what is charged by use, and the model it went on with", () => {
    expect(
      show({
        toInstance: ZHIPU.id,
        method: "fresh_with_handoff",
        model: "glm-5",
      })
    ).toHaveTextContent(
      "switched to Zhipu (Pay as you go) · Takes only the latest messages along · with GLM-5"
    )
  })

  it.each([
    ["source_changed", "Home now uses another account or provider"],
    ["history_refused", "Home couldn't read the earlier session"],
  ] as const)("says why its own session is new: %s", (reason, why) => {
    expect(
      show({
        fromInstance: HOME.id,
        reason,
        because: null,
        method: "fresh_with_history",
      })
    ).toHaveTextContent(`${why} · Takes the whole conversation along`)
  })

  it("opens the one it went on with", () => {
    show()
    fireEvent.click(screen.getByRole("button", { name: "Home" }))
    expect(openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
      source: HOME.id,
    })
  })

  it("says so when the settings don't open", async () => {
    vi.mocked(openSettingsWindow).mockRejectedValue(new Error("no window"))
    show()
    fireEvent.click(screen.getByRole("button", { name: "Home" }))
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith("no window"))
  })

  it("only names one that is gone", () => {
    held.kinds = [
      testSources("claude_code", [WORK], {
        removed: [{ ...HOME, removed_at: "2026-01-01T00:00:00Z" }],
      }),
    ]
    expect(show()).toHaveTextContent("switched to Home")
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("never shows an id, also before the sources are read", () => {
    held.kinds = null
    expect(show().textContent).not.toContain("@")
  })

  it("names an agent with a single source by its own name", () => {
    held.kinds = [testSources("claude_code", [testSource("claude_code")])]
    expect(
      show({
        fromInstance: "claude_code",
        toInstance: "claude_code",
        reason: "source_changed",
        because: null,
      })
    ).toHaveTextContent("Claude Code now uses another account or provider")
  })

  it("reads as one line in Chinese", () => {
    expect(show({ window: "five_hour" }, "zh-CN").textContent).toBe(
      "Work 5 小时额度用完，已换到 Home · 接着原会话"
    )
  })
})
