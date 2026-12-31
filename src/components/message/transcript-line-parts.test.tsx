import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"

const { openInSystemBrowser, reconnect } = vi.hoisted(() => ({
  openInSystemBrowser: vi.fn<(url: string) => Promise<void>>(async () => {}),
  reconnect: vi.fn<(contextKey: string) => Promise<boolean>>(),
}))
vi.mock("@/lib/link-open", () => ({ openInSystemBrowser }))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => ({ reconnect }),
}))
// The sources name themselves; here none is read, so an added one keeps
// what its id says.
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: () => new Promise(() => {}),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

import type { Item } from "@/lib/agent-contract"

import {
  applyFixtureEvents,
  completeTurnEvents,
  fixtureTranscript,
  runtimeSession,
  seedRuntimeSessions,
} from "./__fixtures__/runtime-session"
import {
  OwnConnectionProvider,
  type OwnConnection,
} from "./own-connection-context"
import { ContinuationPart, NoticePart } from "./transcript-line-parts"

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

  it("says which one a conversation couldn't switch to, and why", () => {
    // The params as the backend sends them: a source's id.
    renderEn(
      <NoticePart
        part={notice({
          severity: "warning",
          text: "not switched",
          code: "not_switched",
          params: { to: "claude_code@work", error: "it didn't start" },
        })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "Couldn't switch to work, so the conversation stayed where it was: it didn't start"
    )
    expect(screen.getByRole("note").textContent).not.toContain("@")
  })

  it("says where only the latest went along", () => {
    renderEn(
      <NoticePart
        part={notice({
          severity: "warning",
          text: "not whole",
          code: "not_kept_whole",
          params: { to: "claude_code@work" },
        })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "The whole conversation couldn't be kept: work continues with only the latest messages."
    )
  })

  it("says that a part of the conversation is missing", () => {
    renderEn(
      <NoticePart
        part={notice({ text: "missing", code: "history_unreadable" })}
      />
    )
    expect(screen.getByRole("note")).toHaveTextContent(
      "Part of this conversation can no longer be read from the agent's files."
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

describe("a request Codeg declined", () => {
  const declined = notice({
    severity: "warning",
    text: "declined",
    code: "request_declined",
    params: { instance: "codex@work", name: "item/newThing/request" },
  })

  it("says who asked, for what, and what may help", () => {
    renderEn(<NoticePart part={declined} />)
    expect(screen.getByRole("note").textContent).toBe(
      "Codex asked for something this version of Codeg doesn't support (item/newThing/request), so it was declined. Updating Codeg may help."
    )
  })

  it("keeps the backend's words when it isn't told what", () => {
    renderEn(
      <NoticePart part={{ ...declined, params: { instance: "codex@work" } }} />
    )
    expect(screen.getByRole("note").textContent).toBe("declined")
  })
})

describe("a stop the agent didn't answer", () => {
  const copy = enMessages.Folder.statusBar.connection
  const waiting = notice({
    text: "still finishing",
    code: "stop_waiting",
    params: { instance: "codex@work" },
    itemId: "n1",
  })
  const own: OwnConnection = { contextKey: "tab-1", conversationId: 7 }

  /** Conversation 7, whose running turn `t1` holds the notice. */
  function seedWaiting() {
    const item: Item = {
      id: "n1",
      turn_id: "t1",
      status: "completed",
      type: "notice",
      severity: "info",
      text: "still finishing",
      code: "stop_waiting",
      params: { instance: "codex@work" },
    }
    seedRuntimeSessions(
      runtimeSession(7, {
        transcript: fixtureTranscript([{ turn_id: "t1", attempt: 1 }], [item]),
      })
    )
  }

  function renderWaiting(connection: OwnConnection | null) {
    return renderEn(
      <OwnConnectionProvider value={connection}>
        <NoticePart part={waiting} />
      </OwnConnectionProvider>
    )
  }

  beforeEach(() => {
    reconnect.mockReset()
    seedWaiting()
  })

  it("says the agent was restarted, and the work that ended with it", () => {
    const restarted = (params: Record<string, string>) =>
      notice({ text: "restarted", code: "agent_restarted", params })
    const { rerender } = renderEn(
      <NoticePart part={restarted({ instance: "codex@work" })} />
    )
    expect(screen.getByRole("note").textContent).toBe(
      "Codex didn't respond to Stop, so Codeg restarted it. The conversation can go on."
    )
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <NoticePart part={restarted({ instance: "codex", count: "2" })} />
      </NextIntlClientProvider>
    )
    expect(screen.getByRole("note").textContent).toBe(
      "Codex didn't respond to Stop, so Codeg restarted it. The conversation can go on. 2 background tasks were stopped too."
    )
  })

  it("offers to reconnect while the turn it waits for is open", async () => {
    let back: (connected: boolean) => void = () => {}
    reconnect.mockReturnValue(
      new Promise<boolean>((resolve) => {
        back = resolve
      })
    )
    renderWaiting(own)
    expect(screen.getByRole("note")).toHaveTextContent(
      "Codex is still finishing this turn. Your next message goes out once it ends."
    )
    // What the connection popover says before it interrupts an agent at work.
    expect(screen.getByText(copy.reconnectInterrupts)).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: copy.reconnect }))
    expect(reconnect).toHaveBeenCalledExactlyOnceWith("tab-1")
    expect(
      screen.getByRole("button", { name: copy.reconnecting })
    ).toBeDisabled()
    await act(async () => back(true))

    act(() => applyFixtureEvents(7, ...completeTurnEvents("t1")))
    expect(screen.queryByRole("button")).toBeNull()
    expect(screen.queryByText(copy.reconnectInterrupts)).toBeNull()
    expect(screen.getByRole("note")).toHaveTextContent(/^Codex is still/)
  })

  it("offers nothing where the connection isn't this surface's", () => {
    renderWaiting(null)
    expect(screen.getByRole("note")).toHaveTextContent(
      "Codex is still finishing this turn."
    )
    expect(screen.queryByRole("button")).toBeNull()
  })
})

describe("ContinuationPart", () => {
  it("is a divider without the text the agent was sent", () => {
    renderEn(<ContinuationPart />)
    expect(screen.getByRole("note")).toHaveTextContent(
      /^Continuing where it stopped$/
    )
  })
})
