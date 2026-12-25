import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  refreshAgentInstances,
  resetAgentInstancesForTest,
} from "@/components/agents/instance-picker/use-agent-instances"
import { fixtureTranscript } from "@/components/message/__fixtures__/runtime-session"
import enMessages from "@/i18n/messages/en.json"
import {
  parseMovePlan,
  type MoveOutcome,
  type MovePlan,
  type TurnSummary,
} from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import {
  getConversationMoveFacts,
  setConversationStayOnAccount,
  switchConversationInstance,
} from "@/lib/api/conversation-move"

import {
  account,
  contractFixture,
  failureFixture,
} from "./__fixtures__/agent-contract"
import {
  LimitCard,
  limitedTurnOf,
  resetLimitCards,
  type LimitCardProps,
} from "./limit-card"

vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/api/conversation-move", () => ({
  getConversationMoveFacts: vi.fn(),
  setConversationStayOnAccount: vi.fn(),
  switchConversationInstance: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const LIMIT = failureFixture("usage_limit")
const FAILED: TurnSummary = {
  turn_id: "turn-4",
  attempt: 1,
  stop_reason: "error",
  failure: LIMIT,
}
const COPY: MovePlan = { type: "transplant" }
const HANDOFF = parseMovePlan(contractFixture("move_plan.fresh_with_handoff"))
const BACKGROUND = parseMovePlan(contractFixture("move_plan.refuse"))
const NOT_READY: MovePlan = {
  type: "refuse",
  reason: { type: "target_not_ready" },
}

/** What moving to each account answers; `COPY` for one not listed. */
let plans: Record<string, MovePlan>

const switched = vi.mocked(switchConversationInstance)
const kept = vi.mocked(setConversationStayOnAccount)

const PROPS: LimitCardProps = {
  conversationId: 812,
  agentType: "claude_code",
  account: "claude_code@work",
  turn: {
    turnId: "turn-4",
    attempt: 1,
    limit: LIMIT.limit ?? null,
    resetsAt: null,
  },
  relaying: false,
  revision: 0,
}

function card(over: Partial<LimitCardProps> = {}) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <LimitCard {...PROPS} {...over} />
    </NextIntlClientProvider>
  )
}

const button = (name: string) => screen.findByRole("button", { name })
/** The primary button once its account was checked. */
async function ready(name: string) {
  const found = await button(name)
  await waitFor(() => expect(found).toBeEnabled())
  return found
}

beforeEach(() => {
  plans = {}
  resetLimitCards()
  resetAgentInstancesForTest()
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("claude_code", "Claude Code"),
    account("claude_code@work", "Work", { use_as_backup: true }),
    account("claude_code@backup", "Backup", { use_as_backup: true }),
    account("claude_code@off", "Off", { enabled: false }),
    account("codex", "Codex"),
  ])
  vi.mocked(getConversationMoveFacts).mockImplementation(
    async (_conversation, instance) => ({
      facts: {},
      plan: plans[instance] ?? COPY,
    })
  )
  switched.mockReset()
  kept.mockReset()
  kept.mockResolvedValue(undefined)
})
afterEach(cleanup)

describe("limitedTurnOf", () => {
  const transcript = (turns: TurnSummary[]) => fixtureTranscript(turns, [])
  const DONE: TurnSummary = {
    turn_id: "turn-5",
    attempt: 1,
    stop_reason: "end_turn",
  }

  it("is the last turn when it ended on a usage limit", () => {
    expect(limitedTurnOf(transcript([FAILED]), false)).toEqual({
      turnId: "turn-4",
      attempt: 1,
      limit: LIMIT.limit,
      resetsAt: LIMIT.reset_at,
    })
  })

  it("is none once another turn came, one is on its way, or it failed otherwise", () => {
    expect(limitedTurnOf(transcript([FAILED, DONE]), false)).toBeNull()
    expect(limitedTurnOf(transcript([FAILED]), true)).toBeNull()
    expect(
      limitedTurnOf(
        transcript([{ ...FAILED, failure: { class: "auth", message: "" } }]),
        false
      )
    ).toBeNull()
    expect(
      limitedTurnOf(
        transcript([{ ...FAILED, stop_reason: "cancelled" }]),
        false
      )
    ).toBeNull()
  })

  it("is none without a live connection, or on another account since", () => {
    const live = transcript([FAILED])
    expect(limitedTurnOf({ ...live, connectionId: null }, false)).toBeNull()
    expect(
      limitedTurnOf(
        { ...live, session: { credential_binding: "claude:other" } },
        false
      )
    ).toBeNull()
  })
})

describe("LimitCard", () => {
  it("names the account, the window and the model, and continues on the first backup", async () => {
    switched.mockResolvedValue(
      contractFixture("move_outcome.relay") as MoveOutcome
    )
    render(card())
    expect(
      await screen.findByText(
        "Work reached its weekly limit for claude-fable-1"
      )
    ).toBeInTheDocument()
    await userEvent.click(await ready("Switch to Backup and continue"))
    expect(switched).toHaveBeenCalledWith({
      conversation_id: 812,
      instance_id: "claude_code@backup",
      action: {
        type: "continue_failed_turn",
        turn_id: "turn-4",
        attempt: 1,
      },
    })
    // It went on: the notice says so, the card is done.
    await waitFor(() => expect(screen.queryByTestId("limit-card")).toBeNull())
  })

  it("says when the limit resets, while that is still ahead", async () => {
    const ahead = new Date(Date.now() + 3 * 3_600_000).toISOString()
    const { rerender } = render(
      card({ turn: { ...PROPS.turn, resetsAt: ahead } })
    )
    expect(await screen.findByText(/\(resets .+\)$/)).toBeInTheDocument()
    const past = new Date(Date.now() - 1000).toISOString()
    rerender(card({ turn: { ...PROPS.turn, resetsAt: past } }))
    expect(screen.queryByText(/resets/)).toBeNull()
  })

  it("says it is credits that ran out", async () => {
    const credits = failureFixture("credits")
    render(card({ turn: { ...PROPS.turn, limit: credits.limit ?? null } }))
    expect(
      await screen.findByText("Work is out of credits")
    ).toBeInTheDocument()
  })

  it("lists the other accounts, one that can't take over with why", async () => {
    plans = { claude_code: NOT_READY }
    render(card())
    await ready("Switch to Backup and continue")
    await userEvent.click(await button("Other accounts…"))
    const item = await screen.findByRole("menuitem", { name: /Claude Code/ })
    expect(item).toHaveAttribute("aria-disabled", "true")
    expect(item).toHaveTextContent("This account isn't ready yet.")
    expect(screen.queryByRole("menuitem", { name: /Off|Codex/ })).toBeNull()
  })

  it("skips a backup that isn't ready", async () => {
    plans = { "claude_code@backup": NOT_READY }
    render(card())
    await ready("Switch to Claude Code and continue")
  })

  it("is disabled with the reason when the conversation can't move", async () => {
    const waiting: MovePlan = {
      type: "refuse",
      reason: { type: "ineligible", reason: { type: "pending_requests" } },
    }
    plans = { "claude_code@backup": waiting, claude_code: waiting }
    const { rerender } = render(card())
    expect(
      await screen.findByText(
        "The agent is waiting for your answer. Answer it first."
      )
    ).toBeInTheDocument()
    expect(await button("Switch to Backup and continue")).toBeDisabled()
    // Answered: the accounts are checked again.
    plans = {}
    rerender(card({ revision: 1 }))
    await ready("Switch to Backup and continue")
  })

  it("says what a new session means, and what work would stop", async () => {
    plans = { "claude_code@backup": HANDOFF }
    const { unmount } = render(card())
    expect(
      await screen.findByText(/new session with a summary/)
    ).toBeInTheDocument()
    unmount()
    plans = { "claude_code@backup": BACKGROUND }
    render(card())
    expect(
      await screen.findByText(
        "Work still running in the background is stopped: npm test -- --watch"
      )
    ).toBeInTheDocument()
    await ready("Switch to Backup and continue")
  })

  it("stops being offered once the attempt is no longer the last", async () => {
    switched.mockRejectedValue({ type: "stale" })
    const { unmount } = render(card())
    await userEvent.click(await ready("Switch to Backup and continue"))
    expect(await screen.findByText(/has gone on since/)).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
    // Nor after the list drew it again.
    unmount()
    render(card())
    expect(await screen.findByText(/has gone on since/)).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("keeps a failed move on the card, to try again", async () => {
    switched.mockRejectedValue(contractFixture("move_error.failed"))
    render(card())
    await userEvent.click(await ready("Switch to Backup and continue"))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /^The move failed: /
    )
    await ready("Switch to Backup and continue")
  })

  it("keeps offering the account that was tried, never another in its place", async () => {
    switched.mockImplementation(async () => {
      plans = { "claude_code@backup": NOT_READY }
      throw { type: "refused", reason: { type: "target_not_ready" } }
    })
    render(card())
    await userEvent.click(await ready("Switch to Backup and continue"))
    expect(
      await screen.findByText(/^This account isn't ready yet/)
    ).toBeInTheDocument()
    expect(await button("Switch to Backup and continue")).toBeDisabled()
    expect(
      screen.queryByRole("button", {
        name: "Switch to Claude Code and continue",
      })
    ).toBeNull()
    // Another one only by choosing it.
    switched.mockResolvedValue(
      contractFixture("move_outcome.relay") as MoveOutcome
    )
    await userEvent.click(await button("Other accounts…"))
    await userEvent.click(
      await screen.findByRole("menuitem", { name: /Claude Code/ })
    )
    expect(switched).toHaveBeenCalledTimes(2)
    expect(switched.mock.calls[1]![0].instance_id).toBe("claude_code")
  })

  it("says so when the account that was tried is gone", async () => {
    switched.mockRejectedValue(contractFixture("move_error.failed"))
    render(card())
    await userEvent.click(await ready("Switch to Backup and continue"))
    await ready("Switch to Backup and continue")
    vi.mocked(listAgentInstances).mockResolvedValue([
      account("claude_code", "Claude Code"),
      account("claude_code@work", "Work"),
    ])
    await act(() => refreshAgentInstances())
    expect(
      await screen.findByText("This account is no longer available.")
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", {
        name: "Switch to Claude Code (backup) and continue",
      })
    ).toBeDisabled()
    expect(switched).toHaveBeenCalledTimes(1)
  })

  it("waits for the first account's check instead of offering a later one meanwhile", async () => {
    let answer: (plan: MovePlan) => void = () => {}
    vi.mocked(getConversationMoveFacts).mockImplementation(
      (_conversation, instance) =>
        instance === "claude_code@backup"
          ? new Promise((resolve) => {
              answer = (plan) => resolve({ facts: {}, plan })
            })
          : Promise.resolve({ facts: {}, plan: COPY })
    )
    render(card())
    const first = await button("Switch to Backup and continue")
    await act(async () => {})
    expect(first).toBeDisabled()
    await act(async () => answer(NOT_READY))
    await ready("Switch to Claude Code and continue")
  })

  it("says the next message goes on there when the new session waits for it", async () => {
    switched.mockResolvedValue(
      contractFixture("move_outcome.pending_handoff") as MoveOutcome
    )
    render(card())
    await userEvent.click(await ready("Switch to Backup and continue"))
    expect(
      await screen.findByText(/^Your next message continues on Backup/)
    ).toBeInTheDocument()
  })

  it("keeps the conversation there and offers nothing more when the person stays", async () => {
    const { rerender } = render(card())
    await userEvent.click(await ready("Stay on this account"))
    expect(kept).toHaveBeenCalledExactlyOnceWith(812, true)
    expect(screen.getByTestId("limit-card")).toHaveTextContent(
      "Work reached its weekly limit"
    )
    expect(screen.queryByRole("button")).toBeNull()
    expect(switched).not.toHaveBeenCalled()
    rerender(card({ turn: { ...PROPS.turn, attempt: 2 } }))
    await ready("Switch to Backup and continue")
  })

  it("is there again when staying couldn't be saved", async () => {
    kept.mockRejectedValue(new Error("the disk is full"))
    render(card())
    await userEvent.click(await ready("Stay on this account"))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read or change this setting: the disk is full"
    )
    await ready("Switch to Backup and continue")
  })

  it("holds its buttons while Codeg is moving the conversation itself", async () => {
    render(card({ relaying: true }))
    expect(await button("Switching accounts…")).toBeDisabled()
    expect(await button("Stay on this account")).toBeDisabled()
  })

  it("says the limit and its reset with a single account, and offers no switch", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([
      account("claude_code", "Claude Code"),
    ])
    const ahead = new Date(Date.now() + 3 * 3_600_000).toISOString()
    render(
      card({
        account: "claude_code",
        turn: { ...PROPS.turn, resetsAt: ahead },
      })
    )
    await act(async () => {})
    expect(listAgentInstances).toHaveBeenCalled()
    expect(screen.getByTestId("limit-card")).toHaveTextContent(
      /^Claude Code reached its weekly limit for claude-fable-1 \(resets .+\)$/
    )
    expect(screen.queryByRole("button")).toBeNull()
  })
})
