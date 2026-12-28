import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  needsSignIn,
  notInstalled,
  ready,
  readinessFor,
} from "@/components/agents/readiness-row/test-fixtures"
import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type { FixHandlers } from "@/components/chat/stop-card/source-fixes"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type {
  KindSources,
  PickOutcome,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import {
  useAgentToSetUp,
  type UseAgentToSetUpOptions,
} from "./use-agent-to-set-up"

const h = vi.hoisted(() => ({
  setup: null as unknown as {
    snapshots: ReadinessSnapshot[] | null
    listed: boolean
    fix: ReturnType<typeof vi.fn>
    installGuide: ReturnType<typeof vi.fn>
  },
  openSettings: vi.fn(async () => {}),
  /** Whose sources the fixes are of. */
  fixesOf: null as string | null,
  /** The last fix asked for, and whom to tell. */
  fix: null as { what: string; id?: string; tell: FixHandlers } | null,
}))

vi.mock("@/components/agents/agent-guide", () => ({
  useAgentSetup: ({ enabled }: { enabled: boolean }) => ({
    ...h.setup,
    snapshots: enabled ? h.setup.snapshots : null,
    loadError: null,
    busy: new Set(),
    errors: {},
    dialogs: null,
  }),
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [{ agent_type: "pi", distribution_type: "uvx" }],
    fresh: true,
  }),
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  openSettingsWindow: h.openSettings,
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: () => new Promise(() => {}),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/components/chat/stop-card/source-fixes", () => {
  const ask = (what: string) => (id: string, tell: FixHandlers) => {
    h.fix = { what, id, tell }
  }
  const fixes = {
    dialogs: null,
    busy: false,
    add: (tell: FixHandlers, start?: string) => {
      h.fix = { what: "add", id: start, tell }
    },
    addFound: ask("addFound"),
    signIn: ask("signIn"),
    changeKey: ask("changeKey"),
    turnOn: ask("turnOn"),
    useAlways: ask("useAlways"),
    folder: vi.fn(),
  }
  return {
    useSourceFixes: (kind: string) => {
      h.fixesOf = kind
      return fixes
    },
  }
})

const told = {
  readOptions: vi.fn(),
  onUse: vi.fn(),
  onLeave: vi.fn(),
}
const NONE = { agent: "codex", instance: undefined }

function Panel(options: Partial<UseAgentToSetUpOptions>) {
  const { ready: isReady, missing } = useAgentToSetUp({
    agent: "codex",
    fallback: "claude_code",
    option: NONE,
    folderId: null,
    ...told,
    ...options,
  })
  return (
    <>
      <p>{isReady ? "All there" : "Not yet"}</p>
      {missing}
    </>
  )
}

/** Codex, whose rules pick `next` for a new conversation. */
function codex(next: PickOutcome, more: Partial<KindSources> = {}) {
  const work = testSource("codex@work", "Work")
  const home = testSource("codex@home", "Home")
  return { ...testSources("codex", [work, home]), next, ...more }
}

async function show(
  snapshot: ReadinessSnapshot,
  sources: KindSources[],
  options: Partial<UseAgentToSetUpOptions> = {},
  around: (panel: ReactNode) => ReactNode = (panel) => panel
) {
  h.setup.snapshots = [snapshot]
  useSourcesStore.setState({ kinds: sources })
  const tree = (props: typeof options) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {around(<Panel {...props} />)}
    </NextIntlClientProvider>
  )
  const view = render(tree(options))
  await act(async () => {})
  return (props: typeof options) => act(async () => view.rerender(tree(props)))
}
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })
const says = (text: string) => expect(document.body).toHaveTextContent(text)

beforeEach(() => {
  h.fix = null
  h.setup = {
    snapshots: null,
    listed: true,
    fix: vi.fn(),
    installGuide: vi.fn().mockReturnValue(null),
  }
  h.openSettings.mockClear()
  for (const tell of Object.values(told)) tell.mockReset()
})
afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

describe.each([
  ["on the desktop", (panel: ReactNode) => panel],
  [
    "on the phone",
    (panel: ReactNode) => <MobileUiProvider>{panel}</MobileUiProvider>,
  ],
])("an agent that isn't there, %s", (_, around) => {
  it("is installed from here, the panel out of the dialog's way", async () => {
    await show(notInstalled("codex"), [], {}, around)
    says("Not yet")
    says("Not installed")
    await press("Install")
    expect(told.onLeave).toHaveBeenCalledOnce()
    expect(h.setup.fix).toHaveBeenCalledExactlyOnceWith("codex", "install")
  })
})

describe("an agent that isn't there", () => {
  it("stays in the panel where its install asks nothing", async () => {
    const pi = { agent: "pi" }
    await show(notInstalled("pi"), [], { ...pi, option: pi })
    await press("Install")
    expect(told.onLeave).not.toHaveBeenCalled()
    expect(h.setup.fix).toHaveBeenCalledExactlyOnceWith("pi", "install")
  })

  it("says how an install goes, and offers nothing meanwhile", async () => {
    await show(readinessFor("codex", "installing"), [])
    expect(screen.queryByRole("button")).toBeNull()
  })
})

describe("an agent with nothing to run on", () => {
  it("goes there with what it was given", async () => {
    const update = await show(needsSignIn("codex"), [
      codex(
        { type: "no_source", why: { type: "not_set_up" } },
        { sources: [], add: { login: true } }
      ),
    ])
    says("Codex has no connection yet")
    // No card within the panel.
    expect(document.querySelector("[data-decor-part=notice]")).toBeNull()
    await press("Sign in to Codex")
    expect(told.onLeave).toHaveBeenCalledOnce()
    expect(h.fix).toMatchObject({ what: "add", id: "login" })
    // The dialog is still about it once the panel is closed.
    await update({ agent: null })
    expect(h.fixesOf).toBe("codex")
    await act(async () => h.fix?.tell.onFixed("codex@new"))
    expect(told.onUse).toHaveBeenCalledExactlyOnceWith("codex@new")
  })

  it("asks which, where none is used by itself", async () => {
    await show(ready("codex"), [
      codex({ type: "ask_user", candidates: ["codex@work", "codex@home"] }),
    ])
    await press("Use Home")
    expect(told.onUse).toHaveBeenCalledExactlyOnceWith("codex@home")
    expect(told.onLeave).not.toHaveBeenCalled()
  })

  it("says why turning one on again didn't work", async () => {
    await show(ready("codex"), [
      codex({ type: "no_source", why: { type: "all_off" } }),
    ])
    await press("Turn Work on again")
    expect(h.fix).toMatchObject({ what: "turnOn", id: "codex@work" })
    await act(async () => h.fix?.tell.onGivenUp?.("offline"))
    expect(screen.getByRole("alert")).toHaveTextContent("offline")
    expect(told.onUse).not.toHaveBeenCalled()
  })

  it("leads to the settings when nothing else is known", async () => {
    await show(ready("codex"), [])
    says("Can't be used right now")
    await press("Open settings")
    expect(h.openSettings).toHaveBeenCalledExactlyOnceWith("agents", {
      agentType: "codex",
    })
  })
})

it("asks again whether it can be used, and is ready once it can", async () => {
  const update = await show(needsSignIn("codex"), [
    codex({ type: "no_source", why: { type: "not_set_up" } }),
  ])
  expect(told.readOptions).toHaveBeenCalledOnce()
  h.setup.snapshots = [ready("codex")]
  await act(async () =>
    useSourcesStore.setState({
      kinds: [
        codex({
          type: "picked",
          instance: "codex@work",
          reason: { type: "only" },
        }),
      ],
    })
  )
  expect(told.readOptions).toHaveBeenCalledTimes(2)
  // Nothing is said of it while the answer is on its way.
  expect(screen.queryByRole("status")).toBeNull()
  await update({ option: { agent: "codex", instance: "codex@work" } })
  says("All there")
  expect(screen.queryByRole("button")).toBeNull()
})
