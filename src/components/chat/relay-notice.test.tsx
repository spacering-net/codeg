import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { resetAgentInstancesForTest } from "@/components/agents/instance-picker/use-agent-instances"
import { OwnConnectionProvider } from "@/components/message/own-connection-context"
import { NoticePart } from "@/components/message/transcript-line-parts"
import enMessages from "@/i18n/messages/en.json"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"
import { parseItem, type SessionView } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { resetClock } from "@/lib/usage-limits/format"

import {
  account,
  contractFixture,
  failureFixture,
} from "./__fixtures__/agent-contract"
import { RelayStatusLine } from "./relay-notice"

const { cancel } = vi.hoisted(() => ({
  cancel: vi.fn<(contextKey: string) => Promise<void>>(async () => {}),
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => ({ cancel }),
}))
vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

/** The clock as the queries see it: they collapse its narrow no-break space. */
const clock = (at: string) =>
  resetClock(Date.parse(at), Date.now(), "en").replace(/\s+/g, " ")

function renderEn(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function notSwitched(
  params: Record<string, string>,
  text = ""
): AdaptedNoticePart {
  return {
    type: "notice",
    severity: "warning",
    text,
    detail: null,
    code: "account_not_switched",
    params,
  }
}

beforeEach(() => {
  resetAgentInstancesForTest()
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("claude_code", "Claude Code"),
    account("claude_code@work", "Work"),
    account("claude_code@backup", "Backup"),
  ])
})

describe("the switched notice", () => {
  it("names both accounts, the window, its reset and the model", async () => {
    const item = parseItem(contractFixture("item.notice"))
    if (item?.type !== "notice") throw new Error("item.notice is no notice")
    renderEn(
      <NoticePart
        part={{
          type: "notice",
          severity: "info",
          text: item.text,
          detail: null,
          code: item.code ?? null,
          params: item.params ?? null,
        }}
      />
    )
    expect(
      await screen.findByText(
        `Work reached its 5-hour limit (resets ${clock("2026-12-21T15:00:00Z")}). This conversation continues on Backup with claude-opus-5-5.`
      )
    ).toBeInTheDocument()
  })
})

describe("the notice of an account not switched", () => {
  const reset = "2026-12-24T09:00:00Z"
  it.each([
    [{ reason: "no_backup" }, "no other account is set up as a backup."],
    [
      { reason: "all_exhausted", earliest_reset: reset },
      `every account has reached its usage limit. The earliest resets ${clock(reset)}.`,
    ],
    [{ reason: "all_exhausted" }, "every account has reached its usage limit."],
    [{ reason: "sign_in_needed" }, "the other account needs signing in."],
    [
      { reason: "no_model", model: "claude-opus-5-5" },
      "no other account offers claude-opus-5-5.",
    ],
    [{ reason: "max_tries", tries: "3" }, "stopped after 3 tries."],
    [{ reason: "move_failed", error: "disk full" }, "disk full"],
    [{ reason: "pinned" }, "set to stay on its account."],
    [{ reason: "archived" }, "this conversation was deleted."],
    [{ reason: "unconfirmed" }, "never sent twice."],
  ] as [Record<string, string>, string][])("%j", (params, words) => {
    renderEn(<NoticePart part={notSwitched(params)} />)
    expect(screen.getByRole("note")).toHaveTextContent(words)
  })

  it("keeps the backend's sentence for a reason it doesn't know", () => {
    renderEn(
      <NoticePart part={notSwitched({ reason: "new" }, "Something new.")} />
    )
    expect(screen.getByRole("note")).toHaveTextContent("Something new.")
  })
})

describe("RelayStatusLine", () => {
  const line = (session: SessionView) =>
    renderEn(<RelayStatusLine session={session} account="claude_code@work" />)

  it("says where the conversation is moving to", async () => {
    const event = contractFixture("event.session_patch") as {
      patch: { relay: SessionView["relay"] }
    }
    line({ relay: event.patch.relay })
    expect(
      await screen.findByText("Moving this conversation to Backup…")
    ).toBeInTheDocument()
  })

  it("says until when a parked turn waits", async () => {
    const failure = failureFixture("usage_limit")
    line({ retry: { next_at: failure.reset_at, limit: failure.limit } })
    expect(
      await screen.findByText(
        `Work reached its weekly limit for claude-fable-1. Waiting for the reset: ${clock(failure.reset_at!)}.`
      )
    ).toBeInTheDocument()
  })

  it("stops the waiting turn when told not to wait, for who drives it only", () => {
    cancel.mockClear()
    const session: SessionView = {
      retry: { limit: failureFixture("usage_limit").limit },
    }
    // A viewer's, or a read-only page: said, with nothing to press.
    const { unmount } = line(session)
    expect(screen.getByTestId("relay-parked")).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
    unmount()
    renderEn(
      <OwnConnectionProvider value={{ contextKey: "tab-1", conversationId: 7 }}>
        <RelayStatusLine session={session} account="claude_code@work" />
      </OwnConnectionProvider>
    )
    fireEvent.click(screen.getByRole("button", { name: "Don't wait" }))
    expect(cancel).toHaveBeenCalledExactlyOnceWith("tab-1")
  })

  it("is not there for a finished move or an ordinary retry", () => {
    const { container } = line({
      relay: { state: "done", to: "claude_code", reason: "manual" },
      retry: { attempt: 2 },
    })
    expect(container).toBeEmptyDOMElement()
  })
})
