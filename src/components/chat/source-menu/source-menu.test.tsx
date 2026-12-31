import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import {
  fiveHours,
  ready,
  usage,
} from "@/components/settings/agents/sources/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { SwitchOption } from "@/lib/agent-contract"
import { describeAgentOptions, openSettingsWindow } from "@/lib/api"
import { listAgentReadiness } from "@/lib/api/agent-readiness"
import {
  getSwitchOptions,
  setConversationStays,
  switchSource,
} from "@/lib/api/conversation-source"
import { listSources, SOURCES_CHANGED_EVENT } from "@/lib/api/sources"
import { THEME_COLOR_PREVIEW } from "@/lib/theme-presets"
import type { AgentOptionsSnapshot } from "@/lib/types"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import { refreshSources, resetSourcesForTest } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import { SourceMenuChip, type SourceMenuChipProps } from "./source-menu"
import type { ComposerSourceMenu } from "./use-composer-source"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  describeAgentOptions: vi.fn(),
  openSettingsWindow: vi.fn(),
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  applyReadinessFix: vi.fn(),
  cancelAgentInstall: vi.fn(),
  listAgentReadiness: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  subscribeAgentReadiness: () => () => {},
}))
vi.mock("@/lib/api/conversation-source", () => ({
  getSwitchOptions: vi.fn(),
  setConversationStays: vi.fn(),
  switchSource: vi.fn(),
}))
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
const handlers = vi.hoisted(() => new Map<string, (payload: unknown) => void>())
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: async (event: string, handler: (payload: unknown) => void) => {
    handlers.set(event, handler)
    return () => {}
  },
  onTransportReconnect: () => null,
}))
vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))

const WORK = testSource("claude_code@work", "Work")
const HOME = testSource("claude_code@home", "Home")
const ZHIPU = testSource("claude_code@zhipu", "Zhipu", {
  source_type: "provider",
  provider: { id: 3, name: "Zhipu", billing: "metered" },
})
const OFF = testSource("claude_code@off", "Off", { enabled: false })
const ALL = [WORK, HOME, ZHIPU, OFF]

const onPick = vi.fn()
const DRAFT: ComposerSourceMenu = {
  conversationId: null,
  value: "claude_code@work",
  next: null,
  nextGone: null,
  reason: null,
  gone: null,
  stays: false,
  limits: null,
  locked: false,
  onPick,
}
const OPEN: ComposerSourceMenu = { ...DRAFT, conversationId: 5, onPick: null }

type Around = (chip: ReactNode) => ReactNode

const SURFACES: [string, Around][] = [
  ["on the desktop", (chip) => chip],
  ["on the phone", (chip) => <MobileUiProvider>{chip}</MobileUiProvider>],
]

async function serve(sources = ALL) {
  vi.mocked(listSources).mockResolvedValue([
    testSources("claude_code", sources),
  ])
  await act(() => refreshSources())
}

function inApp(
  menu: ComposerSourceMenu,
  props: Partial<SourceMenuChipProps> = {},
  around: Around = (chip) => chip
) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {around(
        <SourceMenuChip agentType="claude_code" menu={menu} {...props} />
      )}
    </NextIntlClientProvider>
  )
}

function show(...of: Parameters<typeof inApp>) {
  return render(inApp(...of))
}

const chip = () => screen.queryByRole("button", { name: /^Connection/ })
const row = (id: string) =>
  document.querySelector<HTMLElement>(`[data-source="claude_code@${id}"]`)!
const rows = () =>
  [...document.querySelectorAll<HTMLElement>("[data-source]")].map((one) =>
    one.dataset.source!.replace("claude_code@", "")
  )

/** The menu, opened, with what the backend says of the others. */
async function open(
  menu: ComposerSourceMenu,
  options: SwitchOption[] = [
    { instance: HOME.id, carried: "native", same_model: true },
    { instance: ZHIPU.id, carried: "recent", model: "glm-5" },
  ],
  around?: Around
) {
  vi.mocked(getSwitchOptions).mockResolvedValue(options)
  const user = userEvent.setup()
  show(menu, {}, around)
  await user.click(chip()!)
  await waitFor(() => expect(row("home")).toBeInTheDocument())
  if (menu.conversationId !== null) {
    await waitFor(() => expect(row("home")).not.toHaveTextContent("Checking"))
  }
  return user
}

const switched = () => vi.mocked(switchSource).mock.calls.map(([to]) => to)

beforeEach(async () => {
  vi.clearAllMocks()
  resetSourcesForTest()
  resetConversationSourcesForTest()
  useUsageLimitsStore.setState({
    snapshot: null,
    ensure: () => {},
    watch: () => () => {},
  })
  vi.mocked(listAgentReadiness).mockResolvedValue(
    ALL.map(({ id }) => ready(id))
  )
  vi.mocked(openSettingsWindow).mockResolvedValue()
  vi.mocked(setConversationStays).mockResolvedValue()
  vi.mocked(switchSource).mockImplementation(async ({ to }) => ({
    conversation_id: 5,
    instance: to,
  }))
  await serve()
})
afterEach(() => cleanup())

describe("the chip", () => {
  it("names the one in use", () => {
    show(OPEN)
    expect(chip()).toHaveAccessibleName("Connection: Work")
    expect(chip()).toHaveTextContent("Work")
  })

  it("isn't there while the agent has a single source", async () => {
    await serve([WORK])
    show(OPEN)
    expect(chip()).toBeNull()
  })

  it("isn't there while nothing says what the conversation is on", () => {
    show({ ...OPEN, value: null })
    expect(chip()).toBeNull()
  })

  it("asks for a pick in a draft nothing is picked for", () => {
    show({ ...DRAFT, value: null })
    expect(chip()).toHaveAccessibleName("Connection")
  })

  it("has the connection's colour, once it has one", async () => {
    await serve([{ ...WORK, color: "blue" }, HOME])
    show(OPEN)
    expect(
      chip()!.querySelector("svg")!.style.getPropertyValue("--source-tint")
    ).toBe(THEME_COLOR_PREVIEW.blue)
    cleanup()
    show({ ...OPEN, value: HOME.id })
    expect(chip()!.querySelector("svg")).not.toHaveAttribute("style")
  })

  it("has a dot only while something is wrong with it", () => {
    show(OPEN)
    expect(chip()!.querySelector("[data-status]")).toBeNull()
    cleanup()
    show(OPEN, { blocked: true })
    expect(chip()!.querySelector("[data-status]")).toHaveAttribute(
      "data-status",
      "signed_out"
    )
  })

  it("says what is wrong with it", () => {
    useUsageLimitsStore.setState({
      snapshot: usage({ [WORK.id]: [fiveHours(100)] }),
    })
    show(OPEN)
    expect(chip()).toHaveAccessibleName("Connection: Work, Used up")
    cleanup()
    show({ ...OPEN, value: HOME.id }, { blocked: true })
    expect(chip()).toHaveAccessibleName("Connection: Home, Needs sign-in")
    cleanup()
    show({ ...OPEN, value: OFF.id, gone: "turned_off" })
    expect(chip()).toHaveAccessibleName("Connection: Off, Turned off")
  })

  it("says it of the key where there is no sign-in", async () => {
    const provider = { ...ZHIPU, key_hint: "a1b2" }
    await serve([WORK, provider])
    show({ ...OPEN, value: ZHIPU.id }, { blocked: true })
    expect(chip()).toHaveAccessibleName(
      `Connection: Zhipu, ${enMessages.Sources.status.key_refused}`
    )
    cleanup()
    await serve([WORK, { ...provider, out: "no_balance" }])
    show({ ...OPEN, value: ZHIPU.id })
    expect(chip()).toHaveAccessibleName("Connection: Zhipu, No balance left")
  })

  it("says that its provider has no address for the agent", async () => {
    await serve([WORK, { ...ZHIPU, no_address: true }])
    show({ ...OPEN, value: ZHIPU.id })
    expect(chip()).toHaveAccessibleName(
      "Connection: Zhipu, The provider has no address this agent can use"
    )
  })

  it("shows the one the next message goes to", () => {
    show({ ...OPEN, next: { instance: HOME.id } })
    expect(chip()).toHaveAccessibleName(
      "Connection: Work, Home · from the next message on"
    )
  })

  it("stays for a pick that can't be used, with one connection left", async () => {
    await serve([WORK, { ...HOME, enabled: false }])
    show({ ...OPEN, next: { instance: HOME.id }, nextGone: "turned_off" })
    expect(chip()).toHaveAccessibleName("Connection: Work, Home · Turned off")
  })

  it("doesn't open while it is locked", () => {
    show({ ...DRAFT, locked: true })
    expect(chip()).toBeDisabled()
  })

  it("closes its menu once it is locked", async () => {
    vi.mocked(getSwitchOptions).mockResolvedValue([])
    const user = userEvent.setup()
    const { rerender } = show(OPEN)
    await user.click(chip()!)
    await waitFor(() => expect(rows()).not.toEqual([]))
    rerender(inApp({ ...OPEN, locked: true }))
    await waitFor(() => expect(rows()).toEqual([]))
    // Nor does it open again by itself.
    rerender(inApp(OPEN))
    expect(chip()).toBeEnabled()
    expect(rows()).toEqual([])
  })
})

describe("the menu of a draft", () => {
  it.each(SURFACES)("picks one %s", async (_where, around) => {
    const user = await open(DRAFT, [], around)
    // One turned off isn't offered.
    expect(rows()).toEqual(["work", "home", "zhipu"])
    expect(row("work")).toHaveAttribute("aria-pressed", "true")
    await waitFor(() => expect(row("home")).toHaveTextContent("Ready"))
    expect(row("zhipu")).toHaveTextContent("Pay as you go")
    expect(getSwitchOptions).not.toHaveBeenCalled()
    expect(screen.queryByRole("switch")).toBeNull()
    await user.click(row("home"))
    expect(onPick).toHaveBeenCalledWith(HOME.id)
    await waitFor(() => expect(rows()).toEqual([]))
  })

  it("keeps the one it starts on, once the user picked it", async () => {
    const user = await open(DRAFT)
    await user.click(row("work"))
    expect(onPick).toHaveBeenCalledWith(WORK.id)
    await waitFor(() => expect(rows()).toEqual([]))
  })

  it("says why Codeg picked the one it starts on", async () => {
    await open({ ...DRAFT, reason: { type: "rule", rule: "most_left" } })
    expect(
      screen.getByText("Codeg picked the one with the most left")
    ).toBeInTheDocument()
  })

  it("doesn't offer what the folder doesn't use, nor what has no address", async () => {
    await serve([WORK, HOME, { ...ZHIPU, no_address: true }])
    await open({ ...DRAFT, limits: [WORK.id] })
    expect(row("work")).toBeEnabled()
    expect(row("home")).toBeDisabled()
    expect(row("home")).toHaveTextContent("Not used in this folder")
    expect(row("zhipu")).toBeDisabled()
    expect(row("zhipu")).toHaveTextContent(
      "The provider has no address this agent can use"
    )
  })
})

describe("the menu of another agent picked for the next message", () => {
  it.each(SURFACES)("changes the pick %s", async (_where, around) => {
    const user = await open({ ...OPEN, onPick }, [], around)
    expect(rows()).toEqual(["work", "home", "zhipu"])
    // What going on with one of its own agent's would come to isn't asked.
    expect(getSwitchOptions).not.toHaveBeenCalled()
    expect(screen.getByRole("switch")).toBeInTheDocument()
    await user.click(row("home"))
    expect(onPick).toHaveBeenCalledExactlyOnceWith(HOME.id)
    expect(switchSource).not.toHaveBeenCalled()
  })
})

describe("keeping the whole conversation", () => {
  const APART: SwitchOption[] = [
    {
      instance: HOME.id,
      carried: "recent",
      can_keep_all: true,
      same_model: true,
    },
    { instance: ZHIPU.id, carried: "recent", model: "glm-5" },
  ]
  const keep = () =>
    screen.queryByRole("switch", { name: "Keep the whole conversation" })
  const COPIED = "Copies the session and continues it"

  it("says why only the latest goes along, and no more once it is copied", async () => {
    const user = await open(OPEN, [
      { ...APART[0], why: "other_folder" },
      { ...APART[1], why: "refused" },
    ])
    expect(row("home")).toHaveTextContent(
      "Keeps its sessions in another folder: takes only the latest messages along"
    )
    await user.click(keep()!)
    expect(row("home")).toHaveTextContent(COPIED)
    expect(row("home")).not.toHaveTextContent("another folder")
    expect(row("zhipu")).toHaveTextContent(
      "Couldn't read the session: takes only the latest messages along · with glm-5"
    )
  })

  it("isn't offered where nothing could be copied", async () => {
    await open(OPEN)
    expect(keep()).toBeNull()
  })

  it.each(SURFACES)("is asked for before the pick %s", async (_at, around) => {
    const user = await open(OPEN, APART, around)
    expect(keep()).not.toBeChecked()
    expect(row("home")).toHaveTextContent("Takes only the latest messages")
    await user.click(keep()!)
    expect(row("home")).toHaveTextContent(COPIED)
    // It changes nothing for one that can't.
    expect(row("zhipu")).toHaveTextContent("Takes only the latest messages")
    await user.click(row("home"))
    expect(switched()).toEqual([
      { conversationId: 5, to: HOME.id, keepAll: true, when: "now" },
    ])
  })

  it("isn't kept for the next time, nor for one that can't", async () => {
    const user = await open(OPEN, APART)
    await user.click(keep()!)
    await user.click(row("zhipu"))
    expect(switched()).toEqual([
      { conversationId: 5, to: ZHIPU.id, when: "now" },
    ])
    await waitFor(() => expect(rows()).toEqual([]))
    await waitFor(() => expect(chip()).toBeEnabled())
    await user.click(chip()!)
    await waitFor(() => expect(keep()).not.toBeChecked())
  })

  it("can be changed for the one picked for the next message", async () => {
    const picked = { ...OPEN, next: { instance: HOME.id, keep_all: true } }
    const user = await open(picked, APART)
    expect(keep()).toBeChecked()
    expect(row("home")).toHaveTextContent(COPIED)
    // As it stands: nothing to change.
    await user.click(row("home"))
    await waitFor(() => expect(rows()).toEqual([]))
    expect(switched()).toEqual([])
    await user.click(chip()!)
    await waitFor(() => expect(keep()).toBeChecked())
    await user.click(keep()!)
    await user.click(row("home"))
    expect(switched()).toEqual([
      { conversationId: 5, to: HOME.id, when: "now" },
    ])
  })

  it("can still be asked for where the conversation only waits", async () => {
    const waits: SwitchOption[] = [
      ...APART,
      {
        instance: WORK.id,
        carried: "recent",
        can_keep_all: true,
        same_model: true,
      },
    ]
    const user = await open(OPEN, waits)
    expect(row("work")).not.toHaveTextContent("Takes only the latest messages")
    await user.click(keep()!)
    expect(row("work")).toHaveTextContent(COPIED)
    await user.click(row("work"))
    expect(switched()).toEqual([
      { conversationId: 5, to: WORK.id, keepAll: true, when: "now" },
    ])
  })

  it("is shown there once it is picked, and can be taken back", async () => {
    const waits: SwitchOption[] = [
      ...APART,
      { instance: WORK.id, carried: "recent", can_keep_all: true },
    ]
    const picked = { ...OPEN, next: { instance: WORK.id, keep_all: true } }
    const user = await open(picked, waits)
    expect(chip()).toHaveAccessibleName(
      "Connection: Work, Keep the whole conversation · from the next message on"
    )
    expect(keep()).toBeChecked()
    expect(row("work")).toHaveTextContent(COPIED)
    // As it stands.
    await user.click(row("work"))
    await waitFor(() => expect(rows()).toEqual([]))
    expect(switched()).toEqual([])

    await user.click(chip()!)
    await waitFor(() => expect(keep()).toBeChecked())
    await user.click(keep()!)
    await user.click(row("work"))
    expect(switched()).toEqual([
      { conversationId: 5, to: WORK.id, when: "next_message" },
    ])
  })
})

describe("the menu of a conversation", () => {
  it("says how it would go on with each of the others", async () => {
    useUsageLimitsStore.setState({
      snapshot: usage({ [HOME.id]: [fiveHours(30)] }),
    })
    await open(OPEN)
    expect(getSwitchOptions).toHaveBeenCalledWith(5)
    expect(row("home")).toHaveTextContent("70% left")
    expect(row("home")).toHaveTextContent("Continues the same session")
    expect(row("zhipu")).toHaveTextContent(
      "Takes only the latest messages along · with glm-5"
    )
  })

  it.each(SURFACES)("switches with one click %s", async (_where, around) => {
    const user = await open(OPEN, undefined, around)
    await user.click(row("home"))
    expect(switched()).toEqual([
      { conversationId: 5, to: HOME.id, when: "now" },
    ])
    await waitFor(() => expect(rows()).toEqual([]))
  })

  it("asks for a model where the other one hasn't the conversation's", async () => {
    vi.mocked(describeAgentOptions).mockRejectedValue(new Error("not read"))
    const user = await open(OPEN, [
      { instance: HOME.id, carried: "native", same_model: true },
      { instance: ZHIPU.id, carried: "recent" },
    ])
    expect(row("zhipu")).toHaveTextContent(
      "Takes only the latest messages along · you pick a model"
    )
    await user.click(row("zhipu"))
    const dialog = await screen.findByRole("dialog", {
      name: "Which model on Zhipu?",
    })
    expect(switchSource).not.toHaveBeenCalled()
    await user.type(within(dialog).getByRole("combobox"), "glm-5")
    await user.click(await within(dialog).findByRole("option"))
    expect(switched()).toEqual([
      { conversationId: 5, to: ZHIPU.id, model: "glm-5", when: "now" },
    ])
  })

  it("offers the models the agent has there", async () => {
    vi.mocked(describeAgentOptions).mockResolvedValue({
      config_options: [
        {
          id: "model",
          name: "Model",
          category: "model",
          kind: {
            type: "select",
            current_value: "glm-5",
            options: [{ value: "glm-5", name: "GLM-5" }],
            groups: [],
          },
        },
      ],
    } as unknown as AgentOptionsSnapshot)
    const user = await open(OPEN, [
      { instance: HOME.id, carried: "native", same_model: true },
      { instance: ZHIPU.id, carried: "recent" },
    ])
    await user.click(row("zhipu"))
    await user.click(await screen.findByRole("option", { name: "GLM-5" }))
    expect(switched()).toEqual([
      { conversationId: 5, to: ZHIPU.id, model: "glm-5", when: "now" },
    ])
  })

  it("doesn't offer one it can't go on with, and says why", async () => {
    await open(OPEN, [
      { instance: HOME.id, blocked: "no_balance" },
      // Nothing left now, but it can be picked all the same.
      { instance: ZHIPU.id, carried: "native", blocked: "usage_limit" },
    ])
    expect(row("home")).toBeDisabled()
    expect(row("home")).toHaveTextContent("No balance left")
    expect(row("zhipu")).toBeEnabled()
    expect(row("zhipu")).toHaveTextContent("Used up")
  })

  it("has one back while it is open, once its service is", async () => {
    await serve([WORK, { ...HOME, out: "service_down" }, ZHIPU])
    const out = enMessages.Sources.status.service_down
    const zhipu: SwitchOption = { instance: ZHIPU.id, carried: "recent" }
    await open(OPEN, [
      { instance: HOME.id, carried: "native", blocked: "service_down" },
      zhipu,
    ])
    expect(row("home")).toHaveTextContent(out)

    vi.mocked(listSources).mockResolvedValue([testSources("claude_code", ALL)])
    const home: SwitchOption = { instance: HOME.id, carried: "native" }
    vi.mocked(getSwitchOptions).mockResolvedValue([home, zhipu])
    act(() => handlers.get(SOURCES_CHANGED_EVENT)?.({ kind: "claude_code" }))
    await waitFor(() => expect(row("home")).toHaveTextContent("Ready"))
    expect(row("home")).not.toHaveTextContent(out)
    expect(row("home")).toBeEnabled()

    // What was read stays where it can't be read again.
    vi.mocked(getSwitchOptions).mockRejectedValue(new Error("offline"))
    await serve()
    expect(row("home")).toBeEnabled()
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("says of a key that it is the key", async () => {
    await open(OPEN, [
      { instance: HOME.id, blocked: "signed_out" },
      { instance: ZHIPU.id, blocked: "signed_out" },
    ])
    expect(row("home")).toHaveTextContent("Needs sign-in")
    expect(row("zhipu")).toHaveTextContent(enMessages.Sources.status.no_key)
  })

  it("asks before it stops work in the background", async () => {
    vi.mocked(switchSource).mockRejectedValueOnce({
      code: "source_busy",
      message: "busy",
      params: { tasks: ["pnpm dev"] },
    })
    const user = await open(OPEN)
    await user.click(row("home"))
    const question = await screen.findByRole("alertdialog")
    expect(question).toHaveTextContent("pnpm dev")
    await user.click(
      within(question).getByRole("button", { name: "Stop and switch" })
    )
    expect(switched()[1]).toEqual({
      conversationId: 5,
      to: HOME.id,
      when: "now",
      stopBackgroundWork: true,
    })
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("says why it couldn't switch", async () => {
    vi.mocked(switchSource).mockRejectedValue({
      code: "source_not_switched",
      message: "",
      params: { to: HOME.id, message: "it didn't start" },
    })
    const user = await open(OPEN)
    await user.click(row("home"))
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith("Couldn't switch to Home", {
        description: "it didn't start",
      })
    )
  })

  it("takes a pick for the next message back", async () => {
    const user = await open({ ...OPEN, next: { instance: HOME.id } })
    expect(row("home")).toHaveAttribute("aria-pressed", "true")
    expect(row("home")).toHaveTextContent("from the next message on")
    expect(row("work")).toHaveTextContent("In use now")
    await user.click(row("work"))
    expect(switched()).toEqual([
      { conversationId: 5, to: WORK.id, when: "next_message" },
    ])
  })

  it("takes it back to the one in use, whichever that is listed as", async () => {
    // The agent's own settings are the same as Work, which is listed for them.
    vi.mocked(listSources).mockResolvedValue([
      testSources("claude_code", ALL, { own_as: WORK.id }),
    ])
    await act(() => refreshSources())
    const user = await open({
      ...OPEN,
      value: "claude_code",
      next: { instance: HOME.id },
    })
    await user.click(row("work"))
    expect(switched()).toEqual([
      { conversationId: 5, to: "claude_code", when: "next_message" },
    ])
  })

  it.each(["turned_off", "removed"] as const)(
    "keeps a pick that was %s, to be taken back or replaced",
    async (nextGone) => {
      const isRemoved = nextGone === "removed"
      await serve(
        isRemoved ? [WORK, ZHIPU] : [WORK, { ...HOME, enabled: false }, ZHIPU]
      )
      const user = await open(
        { ...OPEN, next: { instance: HOME.id }, nextGone },
        [{ instance: ZHIPU.id, carried: "recent", same_model: true }]
      )
      expect(row("home")).toHaveAttribute("aria-pressed", "true")
      expect(row("home")).toBeDisabled()
      expect(row("home")).toHaveTextContent(
        isRemoved ? "Removed" : "Turned off"
      )
      await waitFor(() => expect(row("zhipu")).toBeEnabled())
      await user.click(row("work"))
      expect(switched()).toEqual([
        { conversationId: 5, to: WORK.id, when: "next_message" },
      ])
    }
  )

  it("only closes for the one it is on", async () => {
    const user = await open(OPEN)
    await user.click(row("work"))
    await waitFor(() => expect(rows()).toEqual([]))
    expect(switchSource).not.toHaveBeenCalled()
  })

  it("still lists the one it is on after it was turned off or removed", async () => {
    await open({ ...OPEN, value: OFF.id, gone: "turned_off" })
    expect(rows()).toEqual(["work", "home", "zhipu", "off"])
    expect(row("off")).toBeDisabled()
    expect(row("off")).toHaveTextContent("Turned off")
    cleanup()
    await open({ ...OPEN, value: "claude_code@gone", gone: "removed" })
    expect(rows()[0]).toBe("gone")
    expect(row("gone")).toHaveTextContent("Removed")
  })

  it("keeps it from being switched automatically", async () => {
    useConversationSourceStore.setState({
      sources: { 5: { conversation_id: 5, instance: WORK.id } },
    })
    const user = await open(OPEN)
    await user.click(
      screen.getByRole("switch", {
        name: "Don't switch this conversation automatically",
      })
    )
    expect(setConversationStays).toHaveBeenCalledWith(5, true)
    expect(useConversationSourceStore.getState().sources[5]?.stays).toBe(true)
  })

  it("opens the connections in the settings", async () => {
    const user = await open(OPEN)
    await user.click(screen.getByRole("button", { name: /Manage connections/ }))
    expect(openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
      source: WORK.id,
    })
    await waitFor(() => expect(rows()).toEqual([]))
  })

  it("says so when the backend couldn't tell how it goes on", async () => {
    vi.mocked(getSwitchOptions).mockRejectedValue(new Error("offline"))
    const user = userEvent.setup()
    show(OPEN)
    await user.click(chip()!)
    expect(await screen.findByRole("alert")).toHaveTextContent("offline")
    expect(row("home")).toBeDisabled()
  })
})
