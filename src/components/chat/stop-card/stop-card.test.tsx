import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type {
  ConversationStop,
  OutReason,
  ReadinessSnapshot,
  SourceSummary,
  StopOffer,
} from "@/lib/agent-contract"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import type { ReadyAgent } from "./agent-options"
import { StopCard, type OtherAgents, type StopCardProps } from "./stop-card"

const WORK = testSource("codex@work", "Work")
const HOME = testSource("codex@home", "Home")
const GLM = testSource("codex@glm", "GLM", {
  source_type: "provider",
  by_key: true,
  key_hint: "1f2a",
  provider: { id: 3, name: "GLM", billing: "metered" },
})
const KINDS = testKinds(WORK, HOME, GLM)

vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: () => new Promise(() => {}),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
const readiness = vi.hoisted(() => ({ snapshots: [] as ReadinessSnapshot[] }))
// How each one stands comes from the usage reports, which nothing here reads.
vi.mock("@/components/chat/source-menu/use-source-items", async () => {
  const { itemsOf } =
    await import("@/components/settings/agents/sources/source-view")
  const { useSourcesStore } = await import("@/stores/sources-store")
  return {
    useSourceItems: (kind: string) => {
      const kinds = useSourcesStore((state) => state.kinds)
      const current = kinds?.find((one) => one.kind === kind)
      const input = {
        snapshots: readiness.snapshots,
        usage: null,
        now: 0,
        label: (source: SourceSummary) => source.name ?? source.id,
      }
      return { items: current ? itemsOf(current, input) : [], now: 0 }
    },
  }
})

const NOW = new Date(2026, 11, 26, 12, 0)
const AT_1430 = new Date(2026, 11, 26, 14, 30).toISOString()
const TO_HOME: StopOffer = { instance: "codex@home", carried: "native" }
const TO_GLM: StopOffer = {
  instance: "codex@glm",
  carried: "recent",
  model: "glm-5.2",
}

const LIMIT = {
  category: "usage_limit",
  message: "You've hit your limit",
  limit: { window_id: "five_hour", scope: { type: "account" } },
} as unknown as ConversationStop["failure"]

function stopOf(more: Partial<ConversationStop> = {}): ConversationStop {
  return {
    conversation_id: 5,
    attempt_id: "a1",
    instance: "codex@work",
    reason: "usage_limit",
    phase: "asking",
    failure: LIMIT,
    until: AT_1430,
    offers: [TO_HOME, TO_GLM],
    ...more,
  }
}

const onAnswer = vi.fn<StopCardProps["onAnswer"]>()
const onFix = vi.fn<StopCardProps["onFix"]>()
const onFront = vi.fn<(to: string) => void>()

function cardOf(
  stop: ConversationStop,
  props: Partial<StopCardProps> = {},
  phone = false
) {
  const card = (
    <StopCard
      kind="codex"
      stop={stop}
      reason={stop.reason}
      source={WORK}
      answering={null}
      fixing={false}
      error={null}
      onAnswer={onAnswer}
      onFix={onFix}
      onFront={onFront}
      {...props}
    />
  )
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? <MobileUiProvider>{card}</MobileUiProvider> : card}
    </NextIntlClientProvider>
  )
}
const show = (...of: Parameters<typeof cardOf>) => render(cardOf(...of))

/** What a button says. A time may be written with a space of its own kind. */
const said = (button: HTMLElement) =>
  (button.textContent || button.getAttribute("aria-label") || "").replace(
    /\s+/g,
    " "
  )
/** The buttons in order, by what they say. */
const buttons = () => screen.getAllByRole("button").map(said)
function press(name: string) {
  const button = screen.getAllByRole("button").find((b) => said(b) === name)
  expect(button, name).toBeDefined()
  fireEvent.click(button as HTMLElement)
}
const NONE = { remember: false, others: null }

beforeEach(() => {
  vi.setSystemTime(NOW)
  useSourcesStore.setState({ kinds: KINDS })
  onAnswer.mockReset()
  onFix.mockReset()
  onFront.mockReset()
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  resetSourcesForTest()
})

describe("a usage limit", () => {
  it("says what ran out, when it is back and how to go on", () => {
    show(stopOf())
    expect(screen.getByText("Work reached its 5-hour limit")).toBeVisible()
    expect(
      screen.getByText("Resets at 02:30 PM, 2 h 30 min left")
    ).toBeVisible()
    expect(buttons()).toEqual([
      "Switch to Home and continue",
      "Continue by itself at 02:30 PM",
      "Other",
      "Don’t continue",
    ])
    press("Switch to Home and continue")
    expect(onAnswer).toHaveBeenLastCalledWith(
      { type: "switch", to: "codex@home" },
      NONE
    )
    press("Continue by itself at 02:30 PM")
    expect(onAnswer).toHaveBeenLastCalledWith({ type: "wait" }, NONE)
    press("Don’t continue")
    expect(onAnswer).toHaveBeenLastCalledWith({ type: "cancel" }, NONE)
  })

  it("names the model it would go on with when that is another one", () => {
    show(stopOf({ offers: [TO_GLM] }))
    press("Switch to GLM and continue (with glm-5.2, pay per use)")
    expect(onAnswer).toHaveBeenCalledWith(
      { type: "switch", to: "codex@glm", model: "glm-5.2" },
      NONE
    )
  })

  it("switches to nothing before what it costs is known", () => {
    useSourcesStore.setState({ kinds: null })
    show(stopOf({ offers: [TO_GLM] }))
    const [to, wait] = screen.getAllByRole("button")
    expect(to).toBeDisabled()
    expect(wait).toBeEnabled()
    cleanup()
    show(stopOf({ phase: "waiting", offers: [TO_GLM] }))
    expect(screen.getAllByRole("button")[0]).toBeDisabled()

    act(() => useSourcesStore.setState({ kinds: KINDS }))
    expect(screen.getAllByRole("button")[0]).toBeEnabled()
  })

  it("nor from the list of the others", () => {
    useSourcesStore.setState({ kinds: null })
    show(stopOf({ phase: "waiting" }))
    press("Use another connection")
    const rows = () =>
      screen
        .getAllByRole("button")
        .filter((row) => row.dataset.slot === "source-option")
    expect(rows()).toHaveLength(2)
    for (const row of rows()) expect(row).toBeDisabled()
    act(() => useSourcesStore.setState({ kinds: KINDS }))
    for (const row of rows()) expect(row).toBeEnabled()
  })

  it("tries again where the reset isn't known", () => {
    show(stopOf({ until: undefined }))
    expect(buttons().slice(0, 2)).toEqual([
      "Switch to Home and continue",
      "Try again",
    ])
    press("Try again")
    expect(onAnswer).toHaveBeenCalledWith({ type: "retry" }, NONE)
  })

  it("with nothing else to go on with, waits or adds one", () => {
    show(stopOf({ offers: [] }))
    expect(buttons()).toEqual([
      "Continue by itself at 02:30 PM",
      "Add connection",
      "Don’t continue",
    ])
    // Nor is there a rule to change.
    expect(screen.queryByRole("checkbox")).toBeNull()
    press("Add connection")
    expect(onFix).toHaveBeenCalledWith("add", NONE)
  })

  it("lists the others behind the button", () => {
    show(stopOf())
    press("Other")
    const row = screen.getByText("GLM").closest("button")
    fireEvent.click(row as HTMLElement)
    expect(onAnswer).toHaveBeenCalledWith(
      { type: "switch", to: "codex@glm", model: "glm-5.2" },
      NONE
    )
    // Another one can be added from there.
    press("Other")
    press("Add connection")
    expect(onFix).toHaveBeenCalledWith("add", NONE)
  })

  it("says that background work comes first", () => {
    show(stopOf({ running_tasks: ["npm run dev", "explore"] }))
    expect(
      screen.getByText(
        "Before switching, it waits for 2 tasks still running in the background"
      )
    ).toBeVisible()
  })
})

describe("keeping the whole conversation", () => {
  const APART = { ...TO_HOME, carried: "recent" as const, can_keep_all: true }
  const FAR = { instance: TO_GLM.instance }
  const keep = () =>
    screen.queryByRole("checkbox", { name: /^Keep the whole conversation/ })

  it("is a tick beside the ways to go on", () => {
    show(stopOf())
    expect(keep()).toBeNull()
    cleanup()
    show(stopOf({ offers: [APART, TO_GLM] }))
    fireEvent.click(keep()!)
    press("Switch to Home and continue")
    expect(onAnswer).toHaveBeenLastCalledWith(
      { type: "switch", to: "codex@home", keep_all: true },
      { ...NONE, keepAll: true }
    )
    // What was ticked is passed on: the backend decides for each conversation.
    press("Other")
    fireEvent.click(screen.getByText("GLM").closest("button") as HTMLElement)
    expect(onAnswer).toHaveBeenLastCalledWith(
      {
        type: "switch",
        to: "codex@glm",
        model: "glm-5.2",
        keep_all: true,
      },
      { ...NONE, keepAll: true }
    )
  })

  it("goes for the others too, when only they can", () => {
    const others = [{ conversation_id: 6, attempt_id: "a6" }]
    show(
      stopOf({
        offers: [
          { ...TO_HOME, others },
          { ...APART, ...FAR },
        ],
      })
    )
    fireEvent.click(keep()!)
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    press("Switch 2 conversations to Home and continue")
    expect(onAnswer).toHaveBeenLastCalledWith(
      { type: "switch", to: "codex@home", keep_all: true },
      expect.objectContaining({ keepAll: true })
    )
  })

  it("is there while it waits, too", () => {
    show(stopOf({ phase: "waiting", offers: [APART] }))
    fireEvent.click(keep()!)
    press("Use Home instead")
    expect(onAnswer).toHaveBeenLastCalledWith(
      { type: "switch", to: "codex@home", keep_all: true },
      NONE
    )
  })
})

describe("the other conversations stopped there, and the rule", () => {
  const others = [6, 7, 8, 9, 10].map((id) => ({
    conversation_id: id,
    attempt_id: `a${id}`,
  }))

  /** Home could take them all, GLM one of them. */
  const HOME_ALL = { ...TO_HOME, others }
  const GLM_ONE = { ...TO_GLM, others: others.slice(0, 1) }

  it("are left alone unless ticked", () => {
    show(stopOf({ offers: [HOME_ALL, TO_GLM] }))
    const boxes = screen.getAllByRole("checkbox")
    expect(boxes).toHaveLength(2)
    for (const box of boxes) expect(box).not.toBeChecked()
    fireEvent.click(
      screen.getByLabelText(
        "Do the same for the 5 other conversations stopped here"
      )
    )
    press("Switch 6 conversations to Home and continue")
    expect(onAnswer).toHaveBeenCalledWith(
      { type: "switch", to: "codex@home" },
      {
        remember: false,
        others: { to: "codex@home", refs: others, paid: false },
      }
    )
  })

  it("are the ones that were shown when they were ticked", () => {
    const { rerender } = show(stopOf({ offers: [GLM_ONE] }))
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    // More of them stop meanwhile.
    rerender(cardOf(stopOf({ offers: [{ ...TO_GLM, others }] })))
    expect(
      screen.getByLabelText(
        "Do the same for the other conversation stopped here"
      )
    ).toBeChecked()
    press("Switch 2 conversations to GLM and continue (pay per use)")
    expect(onAnswer.mock.lastCall?.[1].others?.refs).toEqual(GLM_ONE.others)
  })

  it("are asked about again for one that takes others, or costs", () => {
    const { rerender } = show(stopOf({ offers: [HOME_ALL, GLM_ONE] }))
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    press("Other")
    fireEvent.click(screen.getByText("GLM").closest("button") as HTMLElement)
    expect(onAnswer).not.toHaveBeenCalled()
    expect(onFront).toHaveBeenCalledExactlyOnceWith("codex@glm")

    rerender(
      cardOf(stopOf({ offers: [HOME_ALL, GLM_ONE] }), { front: "codex@glm" })
    )
    expect(
      screen.getByLabelText(
        "Do the same for the other conversation stopped here"
      )
    ).not.toBeChecked()
    press("Switch to GLM and continue (with glm-5.2, pay per use)")
    expect(onAnswer).toHaveBeenCalledExactlyOnceWith(
      { type: "switch", to: "codex@glm", model: "glm-5.2" },
      NONE
    )
  })

  it("go along to another one that takes the same at no cost", () => {
    const own = testSource("codex@new", "New")
    useSourcesStore.setState({ kinds: testKinds(WORK, HOME, own) })
    const TO_NEW: StopOffer = { instance: "codex@new", carried: "native" }
    show(stopOf({ offers: [HOME_ALL, { ...TO_NEW, others }] }))
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    press("Other")
    fireEvent.click(screen.getByText("New").closest("button") as HTMLElement)
    expect(onAnswer.mock.lastCall?.[0]).toMatchObject({ to: "codex@new" })
    expect(onAnswer.mock.lastCall?.[1].others?.refs).toEqual(others)
  })

  it("say when going on costs by use", () => {
    show(stopOf({ offers: [{ ...TO_GLM, others }] }))
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    expect(
      screen.getByRole("button", {
        name: "Switch 6 conversations to GLM and continue (pay per use)",
      })
    ).toBeVisible()
  })

  it("remembers the answer when told to", () => {
    show(stopOf())
    fireEvent.click(screen.getByLabelText("Always do this from now on"))
    press("Continue by itself at 02:30 PM")
    expect(onAnswer).toHaveBeenCalledWith(
      { type: "wait" },
      { remember: true, others: null }
    )
  })

  it("has no rule for what the person has to put right", () => {
    show(stopOf({ reason: "signed_out", offers: [HOME_ALL] }))
    expect(screen.getAllByRole("checkbox")).toHaveLength(1)
    expect(screen.queryByLabelText("Always do this from now on")).toBeNull()
  })
})

describe("the other reasons", () => {
  it.each<[OutReason, SourceSummary, string, string[]]>([
    [
      "no_balance",
      GLM,
      "GLM has no balance left",
      ["Switch to Home and continue", "I’ve topped up, try again"],
    ],
    [
      "signed_out",
      WORK,
      "Work needs you to sign in again",
      ["Sign in again", "Switch to Home and continue"],
    ],
    [
      "key_refused",
      GLM,
      "GLM doesn’t accept this key",
      ["Change the key", "Switch to Home and continue"],
    ],
    // Agents report a refused key as a sign-in that is needed, too.
    [
      "signed_out",
      GLM,
      "GLM doesn’t accept this key",
      ["Change the key", "Switch to Home and continue"],
    ],
    [
      "signed_out",
      { ...GLM, key_hint: undefined },
      "GLM has no key",
      ["Change the key", "Switch to Home and continue"],
    ],
    [
      "service_down",
      GLM,
      "GLM can’t be reached right now",
      ["Try again", "Switch to Home and continue"],
    ],
    [
      "removed",
      WORK,
      "“Work”, which this conversation used, was removed",
      ["Continue with Home"],
    ],
    [
      "turned_off",
      WORK,
      "“Work”, which this conversation uses, is turned off",
      ["Turn it on again", "Switch to Home and continue"],
    ],
    [
      "not_in_this_folder",
      WORK,
      "This folder doesn’t use “Work”",
      ["Switch to Home and continue", "Choose what this folder uses"],
    ],
  ])("%s: says so and what to do", (reason, source, title, expected) => {
    show(
      stopOf({
        reason,
        instance: source.id,
        failure: undefined,
        until: undefined,
        offers: [TO_HOME],
      }),
      { source }
    )
    expect(screen.getByText(title)).toBeVisible()
    expect(buttons()).toEqual([...expected, "Don’t continue"])
  })

  it("asks for the fix, not for an answer, where one is needed", () => {
    show(stopOf({ reason: "signed_out" }))
    press("Sign in again")
    expect(onFix).toHaveBeenCalledWith("sign_in", NONE)
    expect(onAnswer).not.toHaveBeenCalled()
  })

  it("adds what the agent said where the title doesn't tell", () => {
    show(stopOf({ reason: "service_down" }))
    expect(screen.getByText("You've hit your limit")).toBeVisible()
    cleanup()
    show(stopOf({ reason: "signed_out" }))
    expect(screen.queryByText("You've hit your limit")).toBeNull()
  })

  it("says why the last answer didn't work", () => {
    show(stopOf({ error: "It is still used up" }))
    expect(screen.getByRole("alert")).toHaveTextContent("It is still used up")
  })
})

describe("once it is answered", () => {
  it("goes on by itself, and nothing keeps anyone from another choice", () => {
    show(stopOf({ phase: "waiting", offers: [TO_HOME] }))
    expect(screen.getByText("Continues by itself at 02:30 PM")).toBeVisible()
    expect(buttons()).toEqual(["Use Home instead", "Cancel"])
    press("Use Home instead")
    expect(onAnswer).toHaveBeenLastCalledWith(
      { type: "switch", to: "codex@home" },
      NONE
    )
    press("Cancel")
    expect(onAnswer).toHaveBeenLastCalledWith({ type: "cancel" }, NONE)
  })

  it("says what another choice costs", () => {
    show(stopOf({ phase: "waiting", offers: [TO_GLM] }))
    expect(buttons()[0]).toBe("Use GLM instead (with glm-5.2, pay per use)")
  })

  it("looks whether it can go on when the time has come", () => {
    vi.setSystemTime(new Date(2026, 11, 26, 14, 31))
    show(stopOf({ phase: "waiting", offers: [TO_HOME, TO_GLM] }))
    expect(screen.getByText("Checking whether it can go on…")).toBeVisible()
    expect(buttons()).toEqual(["Use another connection", "Cancel"])
  })

  it("shows what was chosen on another device", () => {
    show(
      stopOf({ phase: "taken", answer: { type: "switch", to: "codex@home" } })
    )
    expect(screen.getByText("Switching to Home…")).toBeVisible()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("waits for background work, unless told to stop it", () => {
    show(
      stopOf({
        phase: "taken",
        answer: { type: "switch", to: "codex@home" },
        running_tasks: ["explore", "npm run dev"],
      })
    )
    expect(
      screen.getByText("Switches to Home once 2 background tasks are done")
    ).toBeVisible()
    press("Switch now and stop them")
    expect(onAnswer).toHaveBeenCalledWith(
      { type: "switch", to: "codex@home", stop_background_work: true },
      NONE
    )
  })

  it("can't be answered twice while this answer is on its way", () => {
    show(stopOf(), { answering: { type: "retry" } })
    expect(screen.getByText("Going on…")).toBeVisible()
    expect(screen.queryByRole("button")).toBeNull()
  })
})

describe("going on with another agent", () => {
  const CLAUDE = testSource("claude_code")
  const TO_CLAUDE: ReadyAgent = {
    agent: "claude_code",
    instance: "claude_code",
    carried: "recent",
    model: "opus",
  }
  const onOpen = vi.fn<OtherAgents["onOpen"]>()
  const onPick = vi.fn<OtherAgents["onPick"]>()
  const agentsOf = (more: Partial<OtherAgents> = {}): OtherAgents => ({
    ready: [TO_CLAUDE],
    picked: null,
    onOpen,
    onPick,
    ...more,
  })
  const picked = agentsOf({ ready: [], picked: TO_CLAUDE })
  const rows = () =>
    [
      ...document.querySelectorAll<HTMLButtonElement>(
        "[data-slot='source-option'], [data-slot='agent-option']"
      ),
    ].map((row) => row.dataset.slot)
  const row = () =>
    document.querySelector<HTMLButtonElement>("[data-agent='claude_code']")

  beforeEach(() => {
    readiness.snapshots = []
    onOpen.mockReset()
    onPick.mockReset()
    useSourcesStore.setState({ kinds: testKinds(WORK, HOME, GLM, CLAUDE) })
  })

  it("is in the list of the others, after its agent's own", () => {
    show(stopOf(), { agents: agentsOf() })
    // On no button by itself.
    expect(buttons()).toEqual([
      "Switch to Home and continue",
      "Continue by itself at 02:30 PM",
      "Other",
      "Don’t continue",
    ])
    press("Other")
    expect(onOpen).toHaveBeenCalledTimes(1)
    expect(screen.getByText("Another agent")).toBeVisible()
    expect(rows()).toEqual(["source-option", "agent-option"])
    expect(row()).toHaveTextContent("Claude Code")
    expect(row()).toHaveTextContent(
      "Takes only the latest messages along · opus"
    )
    fireEvent.click(row() as HTMLElement)
    expect(onPick).toHaveBeenCalledExactlyOnceWith(TO_CLAUDE)
    expect(onAnswer).not.toHaveBeenCalled()
    expect(row()).toBeNull()
  })

  it("has that list where its agent has a single other one, too", () => {
    show(stopOf({ offers: [TO_HOME] }))
    expect(buttons()).not.toContain("Other")
    cleanup()
    show(stopOf({ offers: [TO_HOME] }), { agents: agentsOf() })
    press("Other")
    expect(rows()).toEqual(["agent-option"])
  })

  it("has a button of its own where its agent has no other one", () => {
    show(stopOf({ offers: [] }), { agents: agentsOf() })
    expect(buttons()).toEqual([
      "Continue by itself at 02:30 PM",
      "Add connection",
      "Continue with another agent",
      "Don’t continue",
    ])
    press("Continue with another agent")
    expect(rows()).toEqual(["agent-option"])
    fireEvent.click(row() as HTMLElement)
    expect(onPick).toHaveBeenCalledExactlyOnceWith(TO_CLAUDE)
  })

  it("says how it stands only where that is known", () => {
    const standsAs = (auth: ReadinessSnapshot["auth"]) => {
      readiness.snapshots = [
        {
          instance: "claude_code",
          launch: { type: "ready" },
          auth,
          install: { type: "idle" },
        },
      ]
      show(stopOf({ offers: [] }), { agents: agentsOf() })
      press("Continue with another agent")
      const text = row()?.textContent
      cleanup()
      return text
    }
    expect(standsAs("signed_in")).toContain("Ready")
    expect(standsAs("unknown")).toMatch(/Claude CodeTakes only/)
  })

  it("is not mentioned where no other agent is ready", () => {
    show(stopOf({ offers: [] }), { agents: agentsOf({ ready: [] }) })
    expect(buttons()).not.toContain("Continue with another agent")
  })

  it("is there while it waits, as well", () => {
    show(stopOf({ phase: "waiting", offers: [TO_HOME] }), {
      agents: agentsOf(),
    })
    expect(buttons()).toEqual([
      "Use Home instead",
      "Continue with another agent",
      "Cancel",
    ])
  })

  it("lists them on the phone", () => {
    show(stopOf(), { agents: agentsOf() }, true)
    press("Other")
    expect(rows()).toEqual(["source-option", "agent-option"])
  })

  it("is for this conversation and this once: nothing can be ticked", () => {
    const refs = [{ conversation_id: 6, attempt_id: "b1" }]
    const stop = stopOf({ offers: [{ ...TO_HOME, others: refs }] })
    const { rerender } = show(stop, { agents: agentsOf() })
    for (const box of screen.getAllByRole("checkbox")) fireEvent.click(box)
    rerender(cardOf(stop, { agents: picked }))
    const boxes = screen.getAllByRole("checkbox")
    expect(boxes).toHaveLength(2)
    for (const box of boxes) {
      expect(box).toBeDisabled()
      expect(box).not.toBeChecked()
    }
    press("Continue with Claude Code")
    expect(onPick).toHaveBeenCalledExactlyOnceWith(TO_CLAUDE)
    press("Switch to Home and continue")
    expect(onAnswer).toHaveBeenCalledExactlyOnceWith(
      { type: "switch", to: "codex@home" },
      NONE
    )
  })

  it("says what it costs, and waits until that is known", () => {
    const paid = testSource("claude_code", "Zhipu", {
      source_type: "provider",
      provider: { id: 4, name: "Zhipu", billing: "metered" },
    })
    useSourcesStore.setState({ kinds: null })
    show(stopOf(), { agents: picked })
    const button = () =>
      screen.getByRole("button", { name: /^Continue with Claude Code/ })
    expect(button()).toBeDisabled()
    act(() =>
      useSourcesStore.setState({ kinds: testKinds(WORK, HOME, GLM, paid) })
    )
    expect(button()).toBeEnabled()
    expect(button()).toHaveTextContent(
      "Continue with Claude Code (pay per use)"
    )
  })

  it("names the agent it goes to, with which of its sources", () => {
    const answer = { type: "switch", to: "claude_code" } as const
    show(stopOf({ phase: "taken", answer }))
    expect(screen.getByText("Switching to Claude Code…")).toBeVisible()
    cleanup()
    const zhipu = testSource("claude_code@zhipu", "Zhipu")
    useSourcesStore.setState({ kinds: testKinds(WORK, CLAUDE, zhipu) })
    show(
      stopOf({
        phase: "taken",
        answer: { type: "switch", to: "claude_code@zhipu" },
      })
    )
    expect(screen.getByText("Switching to Claude Code (Zhipu)…")).toBeVisible()
  })
})

describe("on the phone", () => {
  it("is the same card", () => {
    show(stopOf(), {}, true)
    expect(screen.getByText("Work reached its 5-hour limit")).toBeVisible()
    press("Switch to Home and continue")
    expect(onAnswer).toHaveBeenCalledTimes(1)
  })
})
