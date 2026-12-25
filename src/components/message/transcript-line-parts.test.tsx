import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type {
  AdaptedNoticePart,
  AdaptedSegmentBoundaryPart,
} from "@/lib/adapters/ai-elements-adapter"

const { openInSystemBrowser } = vi.hoisted(() => ({
  openInSystemBrowser: vi.fn<(url: string) => Promise<void>>(async () => {}),
}))
vi.mock("@/lib/link-open", () => ({ openInSystemBrowser }))
// The accounts name themselves; here none is read, so an added one keeps
// what its id says.
vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: () => new Promise(() => {}),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

import {
  ContinuationPart,
  NoticePart,
  SegmentBoundaryPart,
} from "./transcript-line-parts"

function notice(over: Partial<AdaptedNoticePart> = {}): AdaptedNoticePart {
  return {
    type: "notice",
    severity: "info",
    text: "",
    detail: null,
    code: null,
    params: null,
    ...over,
  }
}

function boundary(
  over: Partial<AdaptedSegmentBoundaryPart> = {}
): AdaptedSegmentBoundaryPart {
  return {
    type: "segment-boundary",
    fromInstance: "claude_code",
    toInstance: "codex@work",
    method: "transplant",
    reason: "manual",
    ...over,
  }
}

function renderEn(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  openInSystemBrowser.mockClear()
})

describe("NoticePart", () => {
  it("makes an agent's sign-in link clickable, opening it exactly as sent", () => {
    const url =
      "https://auth.example.com/authorize?state=a%2Fb&redirect_uri=http%3A%2F%2F127.0.0.1%3A4711%2Fcb"
    renderEn(
      <NoticePart
        part={notice({
          severity: "warning",
          text: `Sign in to linear: ${url}.`,
        })}
      />
    )
    const link = screen.getByRole("link", { name: url })
    expect(link).toHaveAttribute("href", url)
    // The sentence's full stop stays text.
    expect(screen.getByRole("note").textContent).toBe(
      `Sign in to linear: ${url}.`
    )
    fireEvent.click(link)
    expect(openInSystemBrowser).toHaveBeenCalledWith(url)
  })

  it("words one of Codeg's own notices from its code and params", () => {
    // The params as the backend sends them: instance ids.
    renderEn(
      <NoticePart
        part={notice({
          text: "account switched",
          code: "account_switched",
          params: { from: "claude_code@work", to: "claude_code" },
        })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "Claude Code (work) reached its usage limit. This conversation continues on Claude Code."
    )
    expect(screen.getByRole("note").textContent).not.toContain("@")
  })

  it("words a reason it knows, and a generic one for any other", () => {
    const { rerender } = renderEn(
      <NoticePart
        part={notice({
          code: "account_not_switched",
          params: { reason: "all_exhausted" },
        })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "Didn't switch accounts: every account has reached its usage limit"
    )
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <NoticePart
          part={notice({
            code: "account_not_switched",
            params: { reason: "solar_flare" },
          })}
        />
      </NextIntlClientProvider>
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "Didn't switch accounts: something went wrong"
    )
  })

  it("shows the text as sent for a code it doesn't word", () => {
    renderEn(
      <NoticePart
        part={notice({ text: "Something new happened", code: "other" })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent("Something new happened")
  })

  it("counts withdrawn requests", () => {
    renderEn(
      <NoticePart
        part={notice({
          text: "withdrawn",
          code: "requests_withdrawn",
          params: { count: "2" },
        })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "2 requests were withdrawn"
    )
  })
})

describe("SegmentBoundaryPart", () => {
  it("names both instances the way people call them, never as raw ids", () => {
    renderEn(<SegmentBoundaryPart part={boundary()} />)
    const line = screen.getByRole("separator")
    expect(line).toHaveTextContent("Moved from Claude Code to Codex (work)")
    expect(line.textContent).not.toContain("codex@work")
  })

  it("says why when a usage limit or a removal moved it", () => {
    const { rerender } = renderEn(
      <SegmentBoundaryPart part={boundary({ reason: "usage_limit_auto" })} />
    )
    expect(screen.getByRole("separator")).toHaveTextContent(
      "Claude Code reached its usage limit. Continued on Codex (work)"
    )
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SegmentBoundaryPart part={boundary({ reason: "instance_removed" })} />
      </NextIntlClientProvider>
    )
    expect(screen.getByRole("separator")).toHaveTextContent(
      "Claude Code was removed. Continued on Codex (work)"
    )
  })

  it("says a new session started when the account stayed the same", () => {
    renderEn(
      <SegmentBoundaryPart
        part={boundary({
          fromInstance: "codex@work",
          method: "fresh_with_handoff",
        })}
      />
    )
    expect(screen.getByRole("separator")).toHaveTextContent(
      "New session on Codex (work), with a summary of the conversation so far"
    )
  })
})

describe("ContinuationPart", () => {
  it("is a divider without the text the agent was sent", () => {
    renderEn(<ContinuationPart />)
    expect(screen.getByRole("separator")).toHaveTextContent(
      /^Continuing where it stopped$/
    )
  })
})
