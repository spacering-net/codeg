import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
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
  discardTexts,
  useUnsavedText,
} from "@/components/settings/agents/page/text-drafts"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import {
  DEFAULT_SOURCE_POLICY,
  type KindSources,
  type PickOutcome,
  type ReadinessSnapshot,
  type SignInPhase,
  type SourcePolicy,
} from "@/lib/agent-contract"
import { cancelAgentSignIn } from "@/lib/api/agent-auth"
import {
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
} from "@/lib/api/agent-readiness"
import { listModelProviders } from "@/lib/api/model-providers"
import {
  addFoundSource,
  changeTerminalSource,
  getRemoveImpact,
  getSourceEnv,
  listSources,
  listUpgradeNotes,
  removeSource,
  reorderSources,
  repairSourceSharing,
  saveSourceAsProvider,
  setSourcePolicy,
  signOutSource,
  updateSource,
  upgradeNoteSeen,
  type TerminalChange,
} from "@/lib/api/sources"
import type { ModelProviderInfo } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import {
  AgentSources,
  AgentSourcesLayoutProvider,
  SourcePage,
  SourcesOverview,
  type AgentSourcesProps,
} from "."
import { claude, fiveHours, ready, source, usage } from "./test-fixtures"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  addFoundSource: vi.fn(),
  changeTerminalSource: vi.fn(),
  getRemoveImpact: vi.fn(),
  getSourceEnv: vi.fn(),
  listSources: vi.fn(),
  listUpgradeNotes: vi.fn(),
  removeSource: vi.fn(),
  reorderSources: vi.fn(),
  repairSourceSharing: vi.fn(),
  saveSourceAsProvider: vi.fn(),
  setSourcePolicy: vi.fn(),
  signOutSource: vi.fn(),
  updateSource: vi.fn(),
  upgradeNoteSeen: vi.fn(),
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  applyReadinessFix: vi.fn(),
  cancelAgentInstall: vi.fn(),
  listAgentReadiness: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  subscribeAgentReadiness: vi.fn(),
}))

vi.mock("@/lib/api/model-providers", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/model-providers")>()),
  listModelProviders: vi.fn(),
}))

vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [], fresh: true }),
}))

vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async () => () => {}),
  onTransportReconnect: () => null,
}))

// Adding one has tests of its own; here, only that it opens.
vi.mock("./add-source-dialog", () => ({
  AddSourceDialog: ({
    open,
    start,
    resume,
  }: {
    open: boolean
    start?: string
    resume?: string
  }) =>
    open ? <div data-testid="add">{resume ?? start ?? "ways"}</div> : null,
}))

vi.mock("@/lib/api/agent-auth", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/agent-auth")>()),
  cancelAgentSignIn: vi.fn(async () => {}),
}))
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({
    instance,
    open,
    onOpenChange,
  }: {
    instance: string
    open: boolean
    onOpenChange: (open: boolean) => void
  }) =>
    open ? (
      <div data-testid="sign-in" data-instance={instance}>
        <button type="button" onClick={() => onOpenChange(false)}>
          close sign-in
        </button>
      </div>
    ) : null,
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

// jsdom does no layout, so motion never sees a dragged row pass another;
// these stand-ins render the rows and hand the test the callbacks a drag
// fires.
const drag = vi.hoisted(() => ({
  reorder: null as ((next: string[]) => void) | null,
  drop: null as (() => void) | null,
}))
vi.mock("motion/react", () => {
  const MOTION_ONLY = new Set([
    "as",
    "axis",
    "values",
    "onReorder",
    "value",
    "drag",
    "dragListener",
    "dragControls",
    "dragMomentum",
    "layout",
    "layoutDependency",
    "onDragEnd",
  ])
  const domProps = (props: Record<string, unknown>) =>
    Object.fromEntries(
      Object.entries(props).filter(([key]) => !MOTION_ONLY.has(key))
    )
  return {
    Reorder: {
      Group: (props: Record<string, unknown> & { children?: ReactNode }) => {
        drag.reorder = props.onReorder as (next: string[]) => void
        return <ul {...domProps(props)}>{props.children}</ul>
      },
      Item: (props: Record<string, unknown> & { children?: ReactNode }) => {
        drag.drop = props.onDragEnd as () => void
        return <li {...domProps(props)}>{props.children}</li>
      },
    },
    useDragControls: () => ({ start: () => {} }),
  }
})

const WORK = source("claude_code@work", { name: "Work" })
const HOME = source("claude_code@home", { can_sign_out: true, name: "Home" })
const ZHIPU = source("claude_code@zhipu", {
  source_type: "provider",
  account_mode: undefined,
  auto_use: false,
  name: "Zhipu",
  provider: { id: 3, name: "Zhipu", model: JSON.stringify({ main: "glm-5" }) },
})

const PROVIDER: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Zhipu",
  has_key: true,
  key_hint: "a1b2",
  no_key: false,
  endpoints: [
    { protocol: "anthropic_messages", baseUrl: "https://glm.example/claude" },
  ],
  models: [],
  preset_id: null,
  sources: [],
  created_at: "",
  updated_at: "",
}

const watch = vi.fn(() => () => {})
let push: ((snapshot: ReadinessSnapshot) => void) | null = null

/** What the backend has: every read answers this. */
function serve(current: KindSources, readiness?: ReadinessSnapshot[]) {
  vi.mocked(listSources).mockResolvedValue([current])
  vi.mocked(listAgentReadiness).mockResolvedValue(
    readiness ?? current.sources.map(({ id }) => ready(id))
  )
}

function show(
  props: Partial<AgentSourcesProps> = {},
  around: (section: ReactNode) => ReactNode = (section) => section
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {around(<AgentSources kind="claude_code" {...props} />)}
    </NextIntlClientProvider>
  )
}

async function rows(): Promise<(string | null)[]> {
  const list = await screen.findByRole("list", { name: "Connections" })
  return within(list)
    .getAllByRole("listitem")
    .map((row) => row.getAttribute("data-source"))
}

async function rowOf(id: string) {
  const list = await screen.findByRole("list", { name: "Connections" })
  const row = within(list)
    .getAllByRole("listitem")
    .find((item) => item.getAttribute("data-source") === id)
  if (!row) throw new Error(`no row for ${id}`)
  return within(row)
}

/** Opens a source's details: its row's button, whose name starts with it. */
async function open(name: string) {
  const toggle = await screen.findByRole("button", {
    name: new RegExp(`^${name}`),
  })
  fireEvent.click(toggle)
}

const paragraph = (text: string) => (_: string, element: Element | null) =>
  element?.tagName === "P" && element.textContent === text

beforeEach(() => {
  resetSourcesForTest()
  discardTexts()
  vi.clearAllMocks()
  push = null
  serve(claude([WORK, HOME, ZHIPU]))
  useUsageLimitsStore.setState({ snapshot: null, watch })
  vi.mocked(listUpgradeNotes).mockResolvedValue([])
  vi.mocked(upgradeNoteSeen).mockResolvedValue()
  vi.mocked(getSourceEnv).mockResolvedValue({})
  vi.mocked(listModelProviders).mockResolvedValue([PROVIDER])
  vi.mocked(getRemoveImpact).mockResolvedValue({ conversations: 0 })
  vi.mocked(removeSource).mockResolvedValue()
  vi.mocked(reorderSources).mockResolvedValue()
  vi.mocked(repairSourceSharing).mockResolvedValue()
  vi.mocked(saveSourceAsProvider).mockResolvedValue(9)
  vi.mocked(setSourcePolicy).mockResolvedValue()
  vi.mocked(signOutSource).mockResolvedValue()
  vi.mocked(updateSource).mockResolvedValue(WORK)
  vi.mocked(addFoundSource).mockResolvedValue(WORK)
  vi.mocked(refreshAgentReadiness).mockResolvedValue([])
  vi.mocked(subscribeAgentReadiness).mockImplementation((changed) => {
    push = changed
    return () => {}
  })
})

afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

describe("the list", () => {
  it("shows each one in its order, with what is left of it", async () => {
    serve(claude([{ ...WORK, in_terminal: true }, HOME, ZHIPU]))
    useUsageLimitsStore.setState({
      snapshot: usage({ [WORK.id]: [fiveHours(40)] }),
    })
    show()
    expect(await rows()).toEqual([WORK.id, HOME.id, ZHIPU.id])
    const work = await rowOf(WORK.id)
    expect(work.getByText("5 hours 60% left")).toBeInTheDocument()
    expect(work.getByText("Shared with the terminal")).toBeInTheDocument()
    expect((await rowOf(ZHIPU.id)).getByText("glm-5")).toBeInTheDocument()
    expect(watch).toHaveBeenCalledTimes(1)
  })

  it("says once that one is the terminal's", async () => {
    const own = { source_type: "own", in_terminal: true } as const
    serve(claude([source("claude_code", own)]))
    show()
    const row = await rowOf("claude_code")
    expect(row.getByText("Same as terminal")).toBeInTheDocument()
    expect(row.queryByText("Shared with the terminal")).toBeNull()
  })

  it("has nothing to order or to decide with a single one", async () => {
    serve(claude([WORK]))
    show()
    expect(await rows()).toEqual([WORK.id])
    expect(screen.queryByRole("button", { name: /^Move Work/ })).toBeNull()
    expect(screen.queryByRole("switch")).toBeNull()
    expect(screen.queryByText("New conversations use")).toBeNull()
    expect(screen.queryByText(/^New conversations start on/)).toBeNull()
  })

  it("says why a conversation asks when the single one is only used by hand", async () => {
    const next: PickOutcome = { type: "ask_user", candidates: [WORK.id] }
    serve(claude([{ ...WORK, auto_use: false }], { next }))
    show()
    expect(await screen.findByText(/is off for Work/)).toBeInTheDocument()
    expect(
      screen.getByRole("switch", { name: "Use Work automatically" })
    ).not.toBeChecked()
  })

  it("saves the order a drag ends with, and what the arrow keys do", async () => {
    show()
    await rows()
    const dragged = [ZHIPU.id, WORK.id, HOME.id]
    act(() => drag.reorder?.(dragged))
    expect(await rows()).toEqual(dragged)
    expect(reorderSources).not.toHaveBeenCalled()
    serve(claude([ZHIPU, WORK, HOME]))
    act(() => drag.drop?.())
    await waitFor(() =>
      expect(reorderSources).toHaveBeenCalledWith("claude_code", dragged)
    )
    expect(await rows()).toEqual(dragged)

    const handle = screen.getByRole("button", { name: /^Move Zhipu/ })
    fireEvent.keyDown(handle, { key: "ArrowDown" })
    await waitFor(() =>
      expect(reorderSources).toHaveBeenLastCalledWith("claude_code", [
        WORK.id,
        ZHIPU.id,
        HOME.id,
      ])
    )
  })

  it("has a heading over the names and the switches", async () => {
    show()
    await rows()
    expect(screen.getByText("Name")).toBeInTheDocument()
    expect(screen.getByText("Use automatically")).toBeInTheDocument()
  })

  it("goes back to the stored order when it can't be saved", async () => {
    vi.mocked(reorderSources).mockRejectedValue(new Error("locked"))
    show()
    await rows()
    act(() => drag.reorder?.([HOME.id, WORK.id, ZHIPU.id]))
    act(() => drag.drop?.())
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
    await waitFor(async () =>
      expect(await rows()).toEqual([WORK.id, HOME.id, ZHIPU.id])
    )
  })

  it("names the model a service is gone on with once it is used by itself", async () => {
    show()
    const name = "Use Zhipu automatically"
    fireEvent.click(await screen.findByRole("switch", { name }))
    expect(screen.getByRole("switch", { name })).toBeChecked()
    expect(updateSource).toHaveBeenCalledWith(ZHIPU.id, {
      autoUse: true,
      fallbackModel: "glm-5",
    })
    fireEvent.click(
      screen.getByRole("switch", { name: "Use Home automatically" })
    )
    expect(updateSource).toHaveBeenLastCalledWith(HOME.id, { autoUse: false })
    // Read again, it is as the backend has it.
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Use Home automatically" })
      ).toBeChecked()
    )
  })

  it("offers the one thing that puts a source right", async () => {
    serve(claude([WORK, HOME, { ...ZHIPU, auto_use: true }]), [
      ready(WORK.id, { auth: "signed_out" }),
      ready(HOME.id, { fix: "repair_shared_folder" }),
      ready(ZHIPU.id, { auth: "signed_out" }),
    ])
    show()
    const work = await rowOf(WORK.id)
    fireEvent.click(await work.findByRole("button", { name: "Sign in" }))
    expect(screen.getByTestId("sign-in")).toHaveAttribute(
      "data-instance",
      WORK.id
    )
    fireEvent.click(screen.getByRole("button", { name: "close sign-in" }))

    const home = await rowOf(HOME.id)
    fireEvent.click(home.getByRole("button", { name: "Repair" }))
    await waitFor(() => expect(toast.success).toHaveBeenCalled())
    expect(repairSourceSharing).toHaveBeenCalledWith(HOME.id)

    // Its key is its provider's: there is nothing to sign in to.
    const zhipu = await rowOf(ZHIPU.id)
    expect(zhipu.getByText("No key")).toBeInTheDocument()
    expect(zhipu.queryByRole("button", { name: "Sign in" })).toBeNull()
    fireEvent.click(zhipu.getByRole("button", { name: "Change the key" }))
    expect(
      await screen.findByRole("dialog", { name: "Edit Provider" })
    ).toBeInTheDocument()
  })

  it("only looks again at a key the agent's own settings hold", async () => {
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      host: "relay.example",
      by_key: true,
    })
    serve(claude([own]), [ready(own.id, { auth: "signed_out" })])
    show()
    const row = await rowOf(own.id)
    expect(await row.findByText("Key not accepted")).toBeInTheDocument()
    expect(row.queryByRole("button", { name: "Change the key" })).toBeNull()
    fireEvent.click(row.getByRole("button", { name: "Check again" }))
    await waitFor(() =>
      expect(refreshAgentReadiness).toHaveBeenCalledWith(own.id)
    )
  })

  it("says that a balance is gone", async () => {
    serve(claude([{ ...ZHIPU, auto_use: true, out: "no_balance" }, WORK]))
    show()
    const row = await rowOf(ZHIPU.id)
    expect(await row.findByText("No balance left")).toBeInTheDocument()
  })

  it("keeps a pushed state over the answer to an older question", async () => {
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      host: "relay.example",
      by_key: true,
    })
    const out = ready(own.id, { auth: "signed_out" })
    serve(claude([own, HOME]), [out, ready(HOME.id)])
    let answer: (list: ReadinessSnapshot[]) => void = () => {}
    vi.mocked(refreshAgentReadiness).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    show()
    const row = await rowOf(own.id)
    fireEvent.click(await row.findByRole("button", { name: "Check again" }))
    const refused = () => row.queryByText("Key not accepted")
    expect(refused()).toBeInTheDocument()
    act(() => push?.(ready(own.id)))
    expect(refused()).toBeNull()
    await act(async () => answer([out]))
    expect(refused()).toBeNull()
  })

  it("has a line for a login on its way: to go on with, or to end", async () => {
    const line = (id: string, phase: SignInPhase, flow: number) => ({
      id,
      phase,
      flow,
    })
    serve(
      claude([WORK], {
        signing_in: [
          line("claude_code@new", "waiting", 3),
          { ...line("claude_code@side", "failed", 4), name: "Side" },
        ],
      })
    )
    show()
    const going = await screen.findByText("Signing in…")
    const lineOf = (element: HTMLElement) =>
      within(element.closest<HTMLElement>("[data-signing-in]")!)
    const failed = lineOf(screen.getByText("Side"))
    expect(failed.getByText(/wasn’t completed/)).toBeInTheDocument()
    fireEvent.click(failed.getByRole("button", { name: "Don’t add" }))
    await waitFor(() =>
      expect(cancelAgentSignIn).toHaveBeenCalledWith("claude_code@side", 4)
    )
    fireEvent.click(lineOf(going).getByRole("button", { name: "Continue" }))
    expect(screen.getByTestId("add")).toHaveTextContent("claude_code@new")
  })

  it("says where each one's files are", async () => {
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      folder: {
        place: "default",
        path: "/home/me/.claude",
        short: "~/.claude",
      },
    })
    serve(claude([own, WORK]))
    show()
    const row = await rowOf(own.id)
    expect(row.getByTitle("/home/me/.claude")).toHaveTextContent(
      "~/.claude· default"
    )
  })

  it("says why the sources can't be read", async () => {
    vi.mocked(listSources).mockRejectedValue(new Error("no database"))
    show()
    expect(await screen.findByText(/no database/)).toBeInTheDocument()
    expect(screen.queryByRole("list")).toBeNull()
    expect(
      screen.getByRole("button", { name: "Add connection" })
    ).toBeDisabled()
  })
})

describe("what the rules lead to", () => {
  it("says what starts, why, and what comes after it", async () => {
    show()
    const starts =
      "New conversations start on: Work (the first in the list that can be used)"
    expect(await screen.findByText(paragraph(starts))).toBeInTheDocument()
    expect(
      screen.getByText("Once it is used up: asks you whether to switch to Home")
    ).toBeInTheDocument()
  })

  it("greys out what goes by a limit while none can be read", async () => {
    const user = userEvent.setup()
    show()
    await user.click(
      await screen.findByRole("combobox", { name: "New conversations use" })
    )
    const option = (name: string) => screen.getByRole("option", { name })
    const mostLeft = "The one with the most left"
    expect(option(mostLeft)).toHaveAttribute("aria-disabled", "true")
    expect(option("Take turns")).not.toHaveAttribute("aria-disabled", "true")
    await user.keyboard("{Escape}")
    expect(
      screen.getByText(/need a limit that can be read/)
    ).toBeInTheDocument()

    const read = usage({ [WORK.id]: [fiveHours(40)] })
    act(() => useUsageLimitsStore.setState({ snapshot: read }))
    expect(screen.queryByText(/need a limit that can be read/)).toBeNull()
  })

  it("saves an answer, and asks about the way back only after a switch", async () => {
    const user = userEvent.setup()
    show()
    const whenOut = await screen.findByRole("combobox", {
      name: "When it can't be used any more",
    })
    expect(screen.queryByText("Once the first one is back")).toBeNull()
    const policy: SourcePolicy = {
      ...DEFAULT_SOURCE_POLICY,
      when_out: "switch_in_order",
    }
    serve(claude([WORK, HOME, ZHIPU], { policy }))
    await user.click(whenOut)
    const inOrder = "Switch by itself, in order"
    await user.click(screen.getByRole("option", { name: inOrder }))
    expect(setSourcePolicy).toHaveBeenCalledWith("claude_code", policy)
    expect(
      screen.getByText("Once it is used up: switches to Home by itself")
    ).toBeInTheDocument()
    expect(screen.getByText("Once the first one is back")).toBeInTheDocument()
  })

  it("says what starts now once the limits were read again", async () => {
    show()
    const line = (name: string, why: string) =>
      paragraph(`New conversations start on: ${name} (${why})`)
    const first = "the first in the list that can be used"
    expect(await screen.findByText(line("Work", first))).toBeInTheDocument()
    const next: PickOutcome = {
      type: "picked",
      instance: HOME.id,
      reason: { type: "rule", rule: "in_order" },
    }
    serve(claude([WORK, HOME, ZHIPU], { next }))
    const spent = usage({ [WORK.id]: [fiveHours(100)] })
    act(() => useUsageLimitsStore.setState({ snapshot: spent }))
    expect(await screen.findByText(line("Home", first))).toBeInTheDocument()
  })

  it("fixes background work to none that is turned off, but shows one that is", async () => {
    const user = userEvent.setup()
    const policy: SourcePolicy = {
      ...DEFAULT_SOURCE_POLICY,
      background: { type: "fixed", instance: HOME.id },
    }
    const off = { ...HOME, enabled: false }
    serve(claude([WORK, off, { ...ZHIPU, enabled: false }], { policy }))
    show()
    const background = await screen.findByRole("combobox", {
      name: "Sub-agents and background work",
    })
    expect(background).toHaveTextContent("Always Home (turned off)")
    await user.click(background)
    expect(screen.getByRole("option", { name: "Always Work" })).toBeVisible()
    expect(
      screen.getByRole("option", { name: "Always Home (turned off)" })
    ).toHaveAttribute("aria-disabled", "true")
    expect(screen.queryByRole("option", { name: /Zhipu/ })).toBeNull()
  })
})

describe("without any", () => {
  it("offers what is found first: one press is enough", async () => {
    const found = [{ which: "own" as const, account: "me@example.com" }]
    serve(claude([], { found }))
    show()
    expect(
      await screen.findByText("Claude Code has no connection yet")
    ).toBeInTheDocument()
    const ways = screen.getAllByRole("button")
    expect(ways.map((way) => way.textContent)).toEqual([
      expect.stringMatching(/^Use me@example\.com/),
      expect.stringMatching(/^Sign in to Claude Code/),
      expect.stringMatching(/^Use an API key/),
    ])
    serve(claude([WORK]))
    fireEvent.click(ways[0])
    expect(addFoundSource).toHaveBeenCalledWith("claude_code", "own")
    expect(await rows()).toEqual([WORK.id])
    const done = "Connected. You can start now."
    await waitFor(() => expect(toast.success).toHaveBeenCalledWith(done))
  })

  it("goes straight to a way of adding one, and says what is kept", async () => {
    serve(claude([], { removed: [WORK] }))
    show()
    expect(
      await screen.findByText(/earlier conversations are all still here/)
    ).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: /^Use an API key/ }))
    expect(screen.getByTestId("add")).toHaveTextContent("provider")
  })
})

describe("the details", () => {
  it("close with the row, wherever on it that is pressed", async () => {
    show()
    await open("Work")
    const row = screen.getByRole("button", { name: /^Work/ })
    expect(row).toHaveAttribute("aria-expanded", "true")
    // The arrow is drawn over the row's button: the press has to go through.
    const arrow = row
      .closest("[data-source]")
      ?.querySelector(".lucide-chevron-right")
    expect(arrow).toHaveClass("pointer-events-none")
    fireEvent.click(row)
    expect(row).toHaveAttribute("aria-expanded", "false")
  })

  it("renames it, and goes by what it is without a name", async () => {
    serve(claude([{ ...WORK, account: "me@example.com" }, HOME]))
    show()
    await open("Work")
    const name = screen.getByLabelText("Name")
    expect(name).toHaveValue("Work")
    expect(name).toHaveAttribute("placeholder", "me@example.com")
    fireEvent.change(name, { target: { value: " Office " } })
    fireEvent.keyDown(name, { key: "Enter" })
    expect(updateSource).toHaveBeenCalledWith(WORK.id, { name: "Office" })
    await waitFor(() => expect(name).toHaveValue("Work"))
  })

  it("signs out a login that has a sign-in of its own", async () => {
    // Its history is another one's, its sign-in isn't.
    const shares = {
      ...HOME,
      account_mode: "share_history" as const,
    }
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      name: "Terminal",
    })
    serve(claude([shares, own]))
    show()
    await open("Home")
    expect(
      screen.getByRole("button", { name: "Repair shared folder" })
    ).toBeInTheDocument()
    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }))
    await waitFor(() =>
      expect(refreshAgentReadiness).toHaveBeenCalledWith(HOME.id)
    )
    expect(signOutSource).toHaveBeenCalledWith(HOME.id)

    // The terminal would be signed out too.
    await open("Terminal")
    expect(
      await screen.findByRole("button", { name: "Sign in again" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull()
  })

  it("says in the page's language why a login stays signed in", async () => {
    vi.mocked(signOutSource).mockRejectedValue({
      code: "invalid_input",
      message: "claude_code@b is signed in with the login of claude_code@a",
      i18n_key: "SourceSettings.errors.loginShared",
    })
    show()
    await open("Home")
    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }))
    const description = enMessages.SourceSettings.errors.loginShared
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(expect.any(String), {
        description,
      })
    )
  })

  it("shows where the agent's own settings are, and keeps their key as a provider", async () => {
    const path = "/home/me/.claude/settings.json"
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      host: "relay.example",
      key_hint: "a1b2",
      by_key: true,
      found_in: { type: "file", path },
    })
    const openWay = vi.fn()
    const onOpenOwnModels = vi.fn()
    serve(claude([own]))
    show({
      onOpenOwnModels,
      onOpenOther: [{ id: "vertex", label: "Vertex AI", open: openWay }],
    })
    await open("relay.example")
    expect(screen.getByText(path)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Vertex AI" }))
    expect(openWay).toHaveBeenCalled()
    fireEvent.click(screen.getByRole("button", { name: "Edit" }))
    expect(onOpenOwnModels).toHaveBeenCalled()
    fireEvent.click(
      screen.getByRole("button", { name: "Save as a model provider" })
    )
    await waitFor(() => expect(toast.success).toHaveBeenCalled())
    expect(saveSourceAsProvider).toHaveBeenCalledWith("claude_code")
  })

  it("shows a service's address, and saves which of its models are used", async () => {
    show()
    await open("Zhipu")
    const address = await screen.findByText("https://glm.example/claude")
    expect(address).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Edit" }))
    const main = await screen.findByLabelText("Main Model")
    expect(main).toHaveValue("glm-5")
    fireEvent.change(main, { target: { value: "glm-5.2" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    expect(updateSource).toHaveBeenCalledWith(ZHIPU.id, {
      provider: {
        protocol: "anthropic_messages",
        model: JSON.stringify({ main: "glm-5.2" }),
      },
    })
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("leads to the provider that has no address for the agent", async () => {
    const reason = "The provider has no address this agent can use"
    const lost = { ...ZHIPU, auto_use: true, no_address: true }
    // Readiness only looks at the key, and the backend still names it next.
    serve(claude([lost]))
    vi.mocked(listModelProviders).mockResolvedValue([
      {
        ...PROVIDER,
        endpoints: [
          { protocol: "openai_responses", baseUrl: "https://glm.example/v1" },
        ],
      },
    ])
    show()
    const row = await rowOf(lost.id)
    expect(row.getByText(reason)).toBeInTheDocument()
    expect(
      screen.getByText(
        "None can be used right now. A new conversation lets you choose."
      )
    ).toBeInTheDocument()

    await open("Zhipu")
    expect(row.getAllByText(reason)).toHaveLength(2)
    const edit = row.getByRole("button", { name: "Edit provider" })
    await waitFor(() => expect(edit).toBeEnabled())
    fireEvent.click(edit)
    const dialog = await screen.findByRole("dialog", { name: "Edit Provider" })
    const address = await within(dialog).findByDisplayValue(
      "https://glm.example/v1"
    )
    expect(address).toBeInTheDocument()
  })

  it("keeps a vendor's key while something else of it is changed", async () => {
    const key = source("claude_code@key", { name: "Key", by_key: true })
    const add = { key: { env: "VENDOR_KEY", extra: ["VENDOR_REGION"] } }
    serve(claude([key], { add }))
    vi.mocked(getSourceEnv).mockResolvedValue({ VENDOR_KEY: "••••9f3e" })
    show()
    await open("Key")
    const region = screen.getByLabelText("VENDOR_REGION")
    await waitFor(() => expect(region).toBeEnabled())
    // A key has no folder and no sign-in of its own to show.
    expect(screen.queryByRole("button", { name: "Advanced" })).toBeNull()
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull()
    fireEvent.change(region, { target: { value: "eu" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    expect(updateSource).toHaveBeenCalledWith(key.id, {
      env: { VENDOR_KEY: "••••9f3e", VENDOR_REGION: "eu" },
    })
  })

  it("replaces the variables only once they were read", async () => {
    vi.mocked(getSourceEnv).mockResolvedValue({ TOKEN: "••••9f3e" })
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }))
    const env = await screen.findByLabelText("Environment variables")
    await waitFor(() => expect(env).toHaveValue("TOKEN=••••9f3e"))
    fireEvent.change(env, { target: { value: "TOKEN=••••9f3e\nnope" } })
    expect(screen.getByText(/aren't NAME=value: 2/)).toBeInTheDocument()
    const save = screen.getByRole("button", { name: "Save" })
    expect(save).toBeDisabled()
    fireEvent.change(env, { target: { value: "TOKEN=••••9f3e\nA=1" } })
    fireEvent.click(save)
    expect(updateSource).toHaveBeenCalledWith(WORK.id, {
      env: { TOKEN: "••••9f3e", A: "1" },
    })
  })

  it("keeps what is typed when they are closed, until it is saved", async () => {
    const unsaved = () =>
      renderHook(() => useUnsavedText("claude_code")).result.current
    const key = source("claude_code@key", { name: "Key", by_key: true })
    serve(claude([key, HOME], { add: { key: { env: "VENDOR_KEY" } } }))
    vi.mocked(getSourceEnv).mockResolvedValue({ VENDOR_KEY: "••••9f3e" })
    show()
    await open("Key")
    const field = () => screen.getByLabelText(/^API key/)
    await waitFor(() => expect(field()).toBeEnabled())
    fireEvent.change(field(), { target: { value: "sk-new" } })
    const name = screen.getByLabelText("Name")
    fireEvent.change(name, { target: { value: "Office" } })
    await open("Key")
    expect(screen.queryByLabelText("Name")).toBeNull()
    expect(unsaved()).toBe(true)

    await open("Key")
    expect(screen.getByLabelText("Name")).toHaveValue("Office")
    fireEvent.keyDown(screen.getByLabelText("Name"), { key: "Enter" })
    await waitFor(() => expect(screen.getByLabelText("Name")).toBeEnabled())
    expect(field()).toHaveValue("sk-new")
    expect(unsaved()).toBe(true)
    fireEvent.click(await screen.findByRole("button", { name: "Save" }))
    expect(updateSource).toHaveBeenLastCalledWith(key.id, {
      env: { VENDOR_KEY: "sk-new" },
    })
    await waitFor(() => expect(unsaved()).toBe(false))
  })

  it("shows variables typed before, and never saves them before the read", async () => {
    const env = () => screen.findByLabelText("Environment variables")
    vi.mocked(getSourceEnv).mockResolvedValue({ TOKEN: "••••9f3e" })
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }))
    const field = await env()
    await waitFor(() => expect(field).toHaveValue("TOKEN=••••9f3e"))
    fireEvent.change(field, { target: { value: "TOKEN=••••9f3e\nA=1" } })
    await open("Work")

    let read: (env: Record<string, string>) => void = () => {}
    vi.mocked(getSourceEnv).mockReturnValue(
      new Promise((resolve) => {
        read = resolve
      })
    )
    await open("Work")
    expect(await env()).toHaveValue("TOKEN=••••9f3e\nA=1")
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()
    // Another one was added meanwhile: saving would take it away.
    await act(async () => read({ TOKEN: "••••9f3e", B: "2" }))
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled()
    fireEvent.click(
      screen.getByRole("button", { name: "Load the new content" })
    )
    expect(await env()).toHaveValue("B=2\nTOKEN=••••9f3e")
  })
})

describe("using one in the terminal too", () => {
  const SETTINGS = "/home/me/.claude/settings.json"
  const BUTTON = "Use in the terminal too"
  const offered = { ...ZHIPU, can_use_in_terminal: true }
  const own = source("claude_code", {
    source_type: "own",
    account_mode: undefined,
    in_terminal: true,
    account: "me@example.com",
  })
  const change: TerminalChange = {
    from: { account: "me@example.com" },
    to: "Zhipu",
    files: [SETTINGS],
    done: false,
  }

  async function ask(name: string) {
    await open(name)
    fireEvent.click(screen.getByRole("button", { name: BUTTON }))
    return within(await screen.findByRole("alertdialog"))
  }

  it("is offered only where it can be done", async () => {
    serve(claude([WORK, offered]))
    show()
    await open("Work")
    expect(screen.queryByRole("button", { name: BUTTON })).toBeNull()
    await open("Zhipu")
    expect(screen.getByRole("button", { name: BUTTON })).toBeInTheDocument()
  })

  it("says what changes and where before it does it", async () => {
    vi.mocked(changeTerminalSource).mockResolvedValue(change)
    serve(claude([own, offered]))
    show()
    const dialog = await ask("Zhipu")
    expect(
      await dialog.findByText(
        "The terminal uses this now: me@example.com. It will use Zhipu."
      )
    ).toBeInTheDocument()
    expect(
      dialog.getByText("Its address, key and model are written to:")
    ).toBeInTheDocument()
    expect(dialog.getByText(SETTINGS)).toBeInTheDocument()
    expect(
      dialog.getByText(/^“me@example.com” leaves the list.*Add connection/)
    ).toBeInTheDocument()
    expect(changeTerminalSource).toHaveBeenCalledTimes(1)
    expect(changeTerminalSource).toHaveBeenCalledWith(offered.id, false)

    fireEvent.click(dialog.getByRole("button", { name: BUTTON }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(changeTerminalSource).toHaveBeenLastCalledWith(offered.id, true)
    expect(toast.success).toHaveBeenCalledWith(
      "The terminal uses “Zhipu” too now"
    )
  })

  it("takes the key that hides a login out, and says how to keep it", async () => {
    vi.mocked(changeTerminalSource).mockResolvedValue({
      ...change,
      from: { host: "relay.example", key_hint: "a1b2" },
      to: "Work",
    })
    const login = {
      ...WORK,
      account_mode: "same_folder" as const,
      can_use_in_terminal: true,
    }
    const key = {
      ...own,
      account: undefined,
      host: "relay.example",
      by_key: true,
    }
    serve(claude([login, key]))
    show()
    const dialog = await ask("Work")
    expect(
      await dialog.findByText(/this now: relay\.example\. It will use Work\./)
    ).toBeInTheDocument()
    expect(dialog.getByText(/^The sign-in is used once/)).toBeInTheDocument()
    expect(
      dialog.getByText(/save it as a model provider first/)
    ).toBeInTheDocument()
  })

  it("names it as the backend does, but never by its id", async () => {
    vi.mocked(changeTerminalSource).mockResolvedValueOnce({
      ...change,
      to: "Zhipu 2",
    })
    serve(claude([WORK, offered]))
    show()
    const renamed = await ask("Zhipu")
    expect(await renamed.findByText(/It will use Zhipu 2\.$/)).toBeVisible()
    expect(
      renamed.getByText("Use “Zhipu 2” in the terminal too?")
    ).toBeVisible()
    fireEvent.click(renamed.getByRole("button", { name: "Cancel" }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())

    vi.mocked(changeTerminalSource).mockResolvedValueOnce({
      ...change,
      to: offered.id,
    })
    fireEvent.click(screen.getByRole("button", { name: BUTTON }))
    expect(await screen.findByText(/It will use Zhipu\.$/)).toBeVisible()
  })

  it("leaves out what isn't known", async () => {
    vi.mocked(changeTerminalSource).mockResolvedValue({
      ...change,
      from: null,
    })
    serve(claude([WORK, offered]))
    show()
    const dialog = await ask("Zhipu")
    expect(
      await dialog.findByText("The terminal will use Zhipu.")
    ).toBeInTheDocument()
    expect(dialog.queryByText(/leaves the list/)).toBeNull()
  })

  it("shows why it can't be done, and changes nothing", async () => {
    const reason = `${SETTINGS} isn't valid JSON`
    vi.mocked(changeTerminalSource)
      .mockRejectedValueOnce(new Error(reason))
      .mockResolvedValueOnce(change)
      .mockRejectedValueOnce(new Error("disk full"))
    serve(claude([WORK, offered]))
    show()
    const dialog = await ask("Zhipu")
    const confirm = () => dialog.getByRole("button", { name: BUTTON })
    expect(await dialog.findByText(reason)).toBeInTheDocument()
    expect(confirm()).toBeDisabled()

    fireEvent.click(dialog.getByRole("button", { name: "Try again" }))
    await waitFor(() => expect(confirm()).toBeEnabled())
    expect(dialog.queryByText(reason)).toBeNull()
    fireEvent.click(confirm())
    expect(await dialog.findByText("disk full")).toBeInTheDocument()
    expect(toast.success).not.toHaveBeenCalled()
  })
})

describe("removing one", () => {
  it("says what stays first, and signs out only when asked to", async () => {
    vi.mocked(getRemoveImpact).mockResolvedValue({
      conversations: 12,
      fixed: ["Nightly review"],
      shared_by: [HOME.id],
      can_sign_out: true,
    })
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    const dialog = within(await screen.findByRole("alertdialog"))
    expect(
      await dialog.findByText(/^Its 12 conversations are all kept/)
    ).toBeInTheDocument()
    expect(dialog.getByText(/still used by Home/)).toBeInTheDocument()
    expect(dialog.getByText(/Nightly review/)).toBeInTheDocument()
    expect(dialog.queryByText("This is the last one.")).toBeNull()

    fireEvent.click(
      dialog.getByRole("checkbox", { name: "Sign out of the account too" })
    )
    serve(claude([HOME, ZHIPU]))
    fireEvent.click(dialog.getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(removeSource).toHaveBeenCalledWith(WORK.id, true)
    await waitFor(async () => expect(await rows()).toEqual([HOME.id, ZHIPU.id]))
  })

  it("takes what was typed for it along", async () => {
    show()
    await open("Work")
    const name = screen.getByLabelText("Name")
    fireEvent.change(name, { target: { value: "Office" } })
    const unsaved = () =>
      renderHook(() => useUnsavedText("claude_code")).result.current
    expect(unsaved()).toBe(true)
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    const dialog = within(await screen.findByRole("alertdialog"))
    const remove = dialog.getByRole("button", { name: "Remove" })
    await waitFor(() => expect(remove).toBeEnabled())
    fireEvent.click(remove)
    await waitFor(() => expect(unsaved()).toBe(false))
  })

  it("says that the same settings of the terminal leave the list with it", async () => {
    const twin = { ...WORK, in_terminal: true }
    serve(claude([twin, HOME], { own_as: WORK.id }))
    vi.mocked(getRemoveImpact).mockResolvedValue({
      conversations: 0,
      can_sign_out: true,
    })
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    const dialog = within(await screen.findByRole("alertdialog"))
    expect(
      await dialog.findByText(/what the terminal runs on won't be listed/)
    ).toBeInTheDocument()
    const stays = /The sign-in and settings of the terminal stay/
    expect(dialog.getByText(stays)).toBeInTheDocument()
    // Signing out may end the terminal's too: nothing is promised then.
    fireEvent.click(dialog.getByRole("checkbox"))
    expect(dialog.queryByText(stays)).toBeNull()
  })

  it("warns about the last one, and stays open when it can't be removed", async () => {
    serve(claude([WORK]))
    vi.mocked(getRemoveImpact).mockResolvedValue({
      conversations: 0,
      last: true,
    })
    vi.mocked(removeSource).mockRejectedValue(new Error("folder in use"))
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    const dialog = within(await screen.findByRole("alertdialog"))
    expect(await dialog.findByText("This is the last one.")).toBeInTheDocument()
    fireEvent.click(dialog.getByRole("button", { name: "Remove" }))
    expect(await dialog.findByText("folder in use")).toBeInTheDocument()
    expect(removeSource).toHaveBeenCalledWith(WORK.id, false)
  })

  it("waits until it could be read what that means", async () => {
    vi.mocked(getRemoveImpact).mockRejectedValueOnce(new Error("no answer"))
    show()
    await open("Work")
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    const dialog = within(await screen.findByRole("alertdialog"))
    const remove = () => dialog.getByRole("button", { name: "Remove" })
    expect(await dialog.findByText("no answer")).toBeInTheDocument()
    expect(remove()).toBeDisabled()
    fireEvent.click(dialog.getByRole("button", { name: "Try again" }))
    await waitFor(() => expect(remove()).toBeEnabled())
    expect(dialog.queryByText("no answer")).toBeNull()
    expect(dialog.queryByRole("button", { name: "Try again" })).toBeNull()
  })
})

describe("after the update", () => {
  it("says once what became of the way it ran", async () => {
    vi.mocked(listUpgradeNotes).mockResolvedValue([
      { kind: "codex", from: "Team", to: "Team" },
      { kind: "claude_code", from: "Zhipu gateway", to: "Zhipu" },
    ])
    show()
    expect(
      await screen.findByText(/You were using Zhipu gateway.*“Zhipu”/)
    ).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Got it" }))
    expect(upgradeNoteSeen).toHaveBeenCalledWith("claude_code")
    expect(screen.queryByText(/You were using/)).toBeNull()
  })
})

describe("laid out by someone else", () => {
  it("opens a level of its own on a phone, kept by its owner", async () => {
    const onFocusSource = vi.fn()
    const phone = (focusSource: string | null, section: ReactNode) => (
      <MobileUiProvider>
        <AgentSourcesLayoutProvider
          value={{
            focusSource,
            onFocusSource,
            renderLayout: (parts) => (
              <>
                {parts.selectedId ? (
                  <SourcePage parts={parts} />
                ) : (
                  <SourcesOverview parts={parts} detailElsewhere />
                )}
                {parts.dialogs}
              </>
            ),
          }}
        >
          {section}
        </AgentSourcesLayoutProvider>
      </MobileUiProvider>
    )
    show({}, (section) => phone(null, section))
    await open("Home")
    expect(onFocusSource).toHaveBeenCalledWith(HOME.id)
    // The owner didn't go there: the list stays.
    expect(screen.queryByLabelText("Name")).toBeNull()

    cleanup()
    show({}, (section) => phone(HOME.id, section))
    expect(await screen.findByLabelText("Name")).toHaveValue("Home")
    expect(screen.queryByRole("list", { name: "Connections" })).toBeNull()
  })

  it("renders on a phone with the default layout too", async () => {
    show({}, (section) => <MobileUiProvider>{section}</MobileUiProvider>)
    expect(await rows()).toHaveLength(3)
  })
})
