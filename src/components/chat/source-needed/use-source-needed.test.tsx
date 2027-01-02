import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type { FixHandlers } from "@/components/chat/stop-card/source-fixes"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type {
  ConversationStop,
  KindSources,
  NoSource,
  SwitchOption,
} from "@/lib/agent-contract"
import { resetConversationStopsForTest } from "@/stores/conversation-stops-store"
import {
  resetDraftSourcesForTest,
  useDraftSourcesStore,
} from "@/stores/draft-sources-store"
import {
  noteSourceRefusal,
  resetSourceRefusalsForTest,
  useSourceRefusalsStore,
  type SourceRefusal,
} from "@/stores/source-refusals-store"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import {
  useSourceNeeded,
  type SourceNeeded,
  type UseSourceNeededOptions,
} from "./use-source-needed"

const h = vi.hoisted(() => ({
  stop: null as ConversationStop | null,
  options: [] as SwitchOption[],
  pick: vi.fn(),
  stay: vi.fn(),
  openSettings: vi.fn(async () => {}),
  /** The last fix asked for, and whom to tell. */
  fix: null as { what: string; id?: string; tell: FixHandlers } | null,
  folder: vi.fn(),
}))

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  openSettingsWindow: h.openSettings,
}))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: async () => h.stop,
  listConversationStops: async () => [],
}))
vi.mock("@/lib/api/conversation-source", () => ({
  getSwitchOptions: async () => h.options,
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
vi.mock("@/components/chat/source-menu", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/components/chat/source-menu")>()),
  useSwitchSource: () => ({
    pick: h.pick,
    stay: h.stay,
    switching: null,
    dialogs: null,
  }),
}))
// The dialogs have their own test (`source-fixes.test.tsx`).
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
    folder: h.folder,
  }
  return { useSourceFixes: () => fixes }
})

const CODEX = testSources("codex", [
  testSource("codex@work", "Work"),
  testSource("codex@home", "Home"),
])

let needed: SourceNeeded
function Surface(options: UseSourceNeededOptions) {
  const answer = useSourceNeeded(options)
  useEffect(() => {
    needed = answer
  })
  return (
    <>
      {answer.card}
      {answer.dialogs}
    </>
  )
}

const DRAFT: UseSourceNeededOptions = {
  agentType: "codex",
  contextKey: "draft",
  conversationId: null,
  folderId: 7,
  composer: {
    source: null,
    agentInstance: undefined,
    preview: null,
    hold: null,
    refused: null,
    held: true,
    sessionHeld: true,
    limits: null,
    menu: {
      conversationId: null,
      value: null,
      next: null,
      nextGone: null,
      reason: null,
      gone: null,
      stays: false,
      limits: null,
      locked: false,
      onPick: null,
    },
  },
  enabled: true,
  ready: false,
  failed: false,
}
const SETTLED = { ...DRAFT.composer, source: "codex@work", held: false }
const without = (why: NoSource): UseSourceNeededOptions => ({
  ...DRAFT,
  composer: { ...DRAFT.composer, preview: { type: "no_source", why } },
})
/** A conversation on a connection that was removed. */
const GONE: UseSourceNeededOptions = {
  ...DRAFT,
  contextKey: "conversation-5",
  conversationId: 5,
  composer: { ...DRAFT.composer, source: "codex@old", hold: "removed" },
}

async function show(
  options: UseSourceNeededOptions,
  {
    sources = CODEX,
    phone = false,
  }: { sources?: KindSources; phone?: boolean } = {}
) {
  useSourcesStore.setState({ kinds: [sources] })
  const tree = (props: UseSourceNeededOptions) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? (
        <MobileUiProvider>
          <Surface {...props} />
        </MobileUiProvider>
      ) : (
        <Surface {...props} />
      )}
    </NextIntlClientProvider>
  )
  const view = render(tree(options))
  await act(async () => {})
  return (props: UseSourceNeededOptions) =>
    act(async () => view.rerender(tree(props)))
}

const buttons = () =>
  screen.queryAllByRole("button").map((one) => one.textContent)
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })
const pick = () => useDraftSourcesStore.getState().picks.draft

beforeEach(() => {
  h.stop = null
  h.options = []
  h.fix = null
  h.pick.mockReset().mockResolvedValue(true)
  h.stay.mockReset().mockResolvedValue(true)
  h.folder.mockReset()
  h.openSettings.mockClear()
})
afterEach(() => {
  cleanup()
  resetConversationStopsForTest()
  resetDraftSourcesForTest()
  resetSourceRefusalsForTest()
  resetSourcesForTest()
})

describe("another agent picked for the next message", () => {
  it("goes to another source of it by the pick", async () => {
    const onPick = vi.fn()
    const { menu } = GONE.composer
    await show({
      ...GONE,
      composer: { ...GONE.composer, menu: { ...menu, onPick } },
    })
    expect(screen.getByText(/was removed$/)).toBeInTheDocument()
    await press("Add connection")
    await act(async () => h.fix?.tell.onFixed("codex@home"))
    expect(onPick).toHaveBeenCalledExactlyOnceWith("codex@home")
    expect(h.pick).not.toHaveBeenCalled()
  })

  it("is asked about beside the card of the one that stopped", async () => {
    h.stop = {
      conversation_id: 5,
      attempt_id: "a1",
      instance: "claude_code",
      reason: "removed",
      phase: "asking",
    }
    const { menu } = GONE.composer
    await show({
      ...GONE,
      composer: { ...GONE.composer, menu: { ...menu, onPick: vi.fn() } },
    })
    expect(needed.card).not.toBeNull()
    expect(needed.onSendHeld).toBeDefined()
  })
})

describe("a draft with nothing to run on", () => {
  it("shows nothing once something can be used", async () => {
    await show({ ...DRAFT, composer: SETTLED })
    expect(needed.card).toBeNull()
    expect(needed.onSendHeld).toBeUndefined()
  })

  it("signs in or takes a key right there", async () => {
    const empty = testSources("codex", [], {
      add: {
        login: true,
        account_modes: ["separate_folder"],
        protocols: ["openai_responses"],
      },
      found: [{ which: "login", account: "me@example.com" }],
    })
    await show(without({ type: "not_set_up" }), { sources: empty })
    expect(screen.getByText(/has no connection yet/)).toBeInTheDocument()
    expect(buttons()).toEqual([
      "Use me@example.com",
      expect.stringMatching(/^Sign in to /),
      "Use an API key",
    ])
    await press("Use an API key")
    expect(h.fix).toMatchObject({ what: "add", id: "key" })
    await press("Use me@example.com")
    expect(h.fix).toMatchObject({ what: "addFound", id: "login" })
    // What was made usable is the draft's.
    await act(async () => h.fix?.tell.onFixed("codex"))
    expect(pick()).toBe("codex")
  })

  it("takes a key the agent leaves in the user's shell", async () => {
    const found_in = { type: "variable" as const, name: "OPENAI_API_KEY" }
    const empty = testSources("codex", [], {
      found: [{ which: "key", found_in }],
    })
    await show(without({ type: "not_set_up" }), { sources: empty })
    await press("Use API key")
    expect(h.fix).toMatchObject({ what: "addFound", id: "key" })
  })

  it("asks before it uses one that isn't used by itself", async () => {
    await show({
      ...DRAFT,
      composer: {
        ...DRAFT.composer,
        preview: { type: "ask_user", candidates: ["codex@work"] },
      },
    })
    expect(
      screen.getByText("Work isn’t used automatically")
    ).toBeInTheDocument()
    await press("Always use it")
    expect(h.fix).toMatchObject({ what: "useAlways", id: "codex@work" })
    // The rules pick it from now on: no pick of the draft's own.
    await act(async () => h.fix?.tell.onFixed("codex@work"))
    expect(pick()).toBeUndefined()
    await press("Use it this time")
    expect(pick()).toBe("codex@work")
  })

  it("asks which one, where there are several", async () => {
    await show({
      ...DRAFT,
      composer: {
        ...DRAFT.composer,
        preview: {
          type: "ask_user",
          candidates: ["codex@work", "codex@home"],
        },
      },
    })
    expect(buttons()).toEqual(["Use Work", "Use Home"])
    await press("Use Home")
    expect(pick()).toBe("codex@home")
  })

  it("turns one on again", async () => {
    await show(without({ type: "all_off" }))
    await press("Turn Home on again")
    expect(h.fix).toMatchObject({ what: "turnOn", id: "codex@home" })
    await act(async () => h.fix?.tell.onFixed("codex@home"))
    expect(pick()).toBe("codex@home")
  })

  it("signs in again, by name where there are several", async () => {
    await show(without({ type: "sign_in_needed" }))
    expect(buttons()).toEqual(["Sign in to Work", "Sign in to Home"])
    cleanup()
    await show(without({ type: "sign_in_needed" }), {
      sources: testSources("codex", [testSource("codex@work", "Work")]),
    })
    expect(
      screen.getByText("Work needs you to sign in again")
    ).toBeInTheDocument()
    await press("Sign in again")
    expect(h.fix).toMatchObject({ what: "signIn", id: "codex@work" })
  })

  it("asks for another key where there is no sign-in", async () => {
    const glm = testSource("codex@glm", "GLM", {
      source_type: "provider",
      key_hint: "1f2a",
    })
    const key = testSource("codex@key", "Paid", { by_key: true })
    await show(without({ type: "sign_in_needed" }), {
      sources: testSources("codex", [glm]),
    })
    expect(screen.getByText("GLM doesn’t accept this key")).toBeInTheDocument()
    await press("Change the key")
    expect(h.fix).toMatchObject({ what: "changeKey", id: "codex@glm" })
    await act(async () => h.fix?.tell.onFixed("codex@glm"))
    expect(pick()).toBe("codex@glm")
    cleanup()
    await show(without({ type: "sign_in_needed" }), {
      sources: testSources("codex", [glm, key]),
    })
    expect(screen.getByText(/ has no key that works$/)).toBeInTheDocument()
    expect(buttons()).toEqual([
      "Change the key of GLM",
      "Change the key of Paid",
    ])
    cleanup()
    await show(without({ type: "sign_in_needed" }), {
      sources: testSources("codex", [CODEX.sources[0], glm]),
    })
    expect(buttons()).toEqual(["Sign in to Work", "Change the key of GLM"])
  })

  it("leads to the folder where none it may use can be let in", async () => {
    const refused = without({ type: "sign_in_needed" })
    await show(
      { ...refused, composer: { ...refused.composer, limits: ["codex"] } },
      {
        sources: testSources("codex", [
          testSource("codex", "", { source_type: "own", by_key: true }),
          ...CODEX.sources,
        ]),
      }
    )
    expect(buttons()).toEqual([
      "Choose what this folder uses",
      "Add connection",
    ])
  })

  it("says which is back first when all are used up", async () => {
    const at = new Date(Date.now() + 2 * 3_600_000).toISOString()
    await show(
      without({ type: "all_out", instance: "codex@home", earliest: at })
    )
    expect(screen.getByText(/^Home is back first, at /)).toBeInTheDocument()
    expect(buttons()).toEqual(["Add connection", "Use Home anyway"])
    await press("Use Home anyway")
    expect(pick()).toBe("codex@home")
  })

  it("leads to what the folder uses", async () => {
    await show(without({ type: "not_in_this_folder" }))
    await press("Choose what this folder uses")
    expect(h.folder).toHaveBeenCalledExactlyOnceWith(7)
    cleanup()
    await show({ ...without({ type: "not_in_this_folder" }), folderId: null })
    expect(buttons()).toEqual(["Add connection"])
  })

  it("leads to the settings when it can't tell more", async () => {
    await show(without({ type: "other" }))
    await press("Manage connections")
    expect(h.openSettings).toHaveBeenCalledExactlyOnceWith("agents", {
      agentType: "codex",
    })
  })

  it("offers what it would start on when the picked one is gone", async () => {
    await show({
      ...DRAFT,
      composer: {
        ...DRAFT.composer,
        source: "codex@home",
        hold: "turned_off",
        preview: {
          type: "picked",
          instance: "codex@work",
          reason: { type: "rule", rule: "in_order" },
        },
      },
    })
    expect(screen.getByText("“Home” is turned off")).toBeInTheDocument()
    expect(buttons()).toEqual(["Use Work", "Turn it on again"])
    await press("Use Work")
    expect(pick()).toBe("codex@work")
  })

  it("says why a fix didn't work until the next try", async () => {
    await show(without({ type: "all_off" }))
    await press("Turn Work on again")
    await act(async () => h.fix?.tell.onGivenUp?.("disk full"))
    expect(screen.getByRole("alert")).toHaveTextContent("disk full")
    await press("Turn Work on again")
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("is the same on a phone", async () => {
    await show(without({ type: "all_off" }), { phone: true })
    expect(buttons()).toEqual(["Turn Work on again", "Turn Home on again"])
  })
})

describe("a conversation on one that is gone", () => {
  it("goes on with another one, or a new one", async () => {
    const home: SwitchOption = {
      instance: "codex@home",
      carried: "native",
      same_model: true,
    }
    h.options = [
      home,
      { instance: "codex@work", carried: "native", blocked: "usage_limit" },
    ]
    await show(GONE)
    expect(buttons()).not.toContain("Continue with Work")
    await press("Continue with Home")
    expect(h.pick).toHaveBeenCalledExactlyOnceWith(home, false)
    cleanup()
    h.options = []
    await show(GONE)
    expect(buttons()).toEqual(["Add connection"])
    await press("Add connection")
    expect(h.fix?.what).toBe("add")
    await act(async () => h.fix?.tell.onFixed("codex@new"))
    expect(h.pick).toHaveBeenLastCalledWith({
      instance: "codex@new",
      same_model: true,
    })
  })

  it("stays where it is once that can be used again", async () => {
    await show({
      ...GONE,
      composer: { ...GONE.composer, source: "codex@home", hold: "turned_off" },
    })
    await press("Turn it on again")
    await act(async () => h.fix?.tell.onFixed("codex@home"))
    expect(h.pick).not.toHaveBeenCalled()
  })

  it("offers the one it is on when the pick for later is gone", async () => {
    await show({
      ...GONE,
      composer: {
        ...GONE.composer,
        source: "codex@work",
        menu: {
          ...GONE.composer.menu,
          conversationId: 5,
          value: "codex@work",
          next: { instance: "codex@home" },
          nextGone: "removed",
        },
      },
    })
    expect(screen.getByText("“Home” was removed")).toBeInTheDocument()
    expect(buttons()).toEqual(["Continue with Work"])
    await press("Continue with Work")
    expect(h.stay).toHaveBeenCalledExactlyOnceWith("codex@work")
    expect(h.pick).not.toHaveBeenCalled()
  })

  it("leaves it to the stopped conversation's own card", async () => {
    h.stop = {
      conversation_id: 5,
      attempt_id: "a1",
      instance: "codex@old",
      reason: "removed",
      phase: "asking",
    }
    await show(GONE)
    expect(needed.card).toBeNull()
    expect(needed.onSendHeld).toBeUndefined()
  })
})

describe("a conversation whose first message was refused", () => {
  const refused: SourceRefusal = {
    code: "source_ask",
    candidates: ["codex@work"],
  }
  const REFUSED: UseSourceNeededOptions = {
    ...GONE,
    composer: {
      ...GONE.composer,
      source: "codex@work",
      hold: null,
      preview: { type: "ask_user", candidates: ["codex@work"] },
      refused,
    },
  }

  it("asks what its draft would have", async () => {
    await show(REFUSED)
    expect(
      screen.getByText("Work isn’t used automatically")
    ).toBeInTheDocument()
    expect(buttons()).toEqual(["Use it this time", "Always use it"])
    // It is on that one by the rules only: it has to be told.
    await press("Use it this time")
    expect(h.pick).toHaveBeenCalledExactlyOnceWith({
      instance: "codex@work",
      same_model: true,
    })
  })

  it("is settled once the rules pick it", async () => {
    noteSourceRefusal(5, refused)
    await show(REFUSED)
    await press("Always use it")
    expect(useSourceRefusalsStore.getState().refused).toHaveProperty("5")
    await act(async () => h.fix?.tell.onFixed("codex@work"))
    expect(useSourceRefusalsStore.getState().refused).toEqual({})
    expect(h.pick).not.toHaveBeenCalled()
  })
})

describe("a message sent with nothing to run on", () => {
  const send = vi.fn()
  beforeEach(() => send.mockReset())
  const hold = () => act(async () => needed.onSendHeld?.(send))
  const FINE = { ...DRAFT, composer: SETTLED, ready: true }

  it("goes out once by itself when all is there", async () => {
    const next = await show(without({ type: "all_off" }))
    await hold()
    expect(
      screen.getByText("Your message is sent by itself once this is settled")
    ).toBeInTheDocument()
    // The way out is under the keyboard already.
    expect(
      screen.getByRole("button", { name: "Turn Work on again" })
    ).toHaveFocus()

    await next({ ...DRAFT, composer: SETTLED })
    expect(send).not.toHaveBeenCalled()
    expect(screen.getByText(/^Connected\./)).toBeInTheDocument()

    await next({ ...DRAFT, composer: SETTLED, ready: true })
    expect(send).toHaveBeenCalledTimes(1)
    expect(needed.card).toBeNull()
    await next({ ...DRAFT, composer: SETTLED, ready: false })
    await next({ ...DRAFT, composer: SETTLED, ready: true })
    expect(send).toHaveBeenCalledTimes(1)
  })

  it("asks for a connection at once where there is none", async () => {
    await show(without({ type: "not_set_up" }), {
      sources: testSources("codex", []),
    })
    await hold()
    expect(h.fix).toMatchObject({ what: "add", id: undefined })
  })

  it("stays in the composer when it was given up", async () => {
    const next = await show(without({ type: "all_off" }))
    await hold()
    await press("Don’t send it")
    await next(FINE)
    expect(send).not.toHaveBeenCalled()

    // So does closing the dialog that would have settled it.
    await next(without({ type: "all_off" }))
    await hold()
    await press("Turn Work on again")
    await act(async () => h.fix?.tell.onGivenUp?.())
    await next(FINE)
    expect(send).not.toHaveBeenCalled()
  })

  it.each([
    ["draft", { contextKey: "another" }],
    ["agent", { agentType: "claude_code" }],
    ["folder", { folderId: 8 }],
  ] as const)("isn't sent for another %s", async (_, other) => {
    const next = await show(without({ type: "all_off" }))
    await hold()
    await next({ ...FINE, ...other })
    await next(FINE)
    expect(send).not.toHaveBeenCalled()
  })

  it("waits for the way out that was chosen, whatever else works", async () => {
    const next = await show(without({ type: "all_off" }))
    await hold()
    await press("Turn Work on again")
    const work = h.fix
    await next(FINE)
    expect(send).not.toHaveBeenCalled()

    // Another one chosen since is the one that counts.
    await next(without({ type: "all_off" }))
    await press("Turn Home on again")
    await act(async () => work?.tell.onGivenUp?.("disk full"))
    await act(async () => work?.tell.onFixed("codex@work"))
    expect(screen.queryByRole("alert")).toBeNull()
    expect(pick()).toBeUndefined()
    await act(async () => h.fix?.tell.onFixed("codex@home"))
    expect(pick()).toBe("codex@home")
    await next(FINE)
    expect(send).toHaveBeenCalledTimes(1)
  })

  it.each([
    ["goes out once the switch is through", true],
    ["stays there when the switch was cancelled, or failed", false],
  ])("%s", async (_, went) => {
    h.options = [{ instance: "codex@home", carried: "recent" }]
    h.pick.mockResolvedValue(went)
    const next = await show(GONE)
    await hold()
    await press("Continue with Home")
    expect(h.pick).toHaveBeenCalledTimes(1)
    await next({
      ...GONE,
      composer: { ...SETTLED, source: "codex@home" },
      ready: true,
    })
    expect(send).toHaveBeenCalledTimes(went ? 1 : 0)
  })

  it("stays there when the agent couldn't be started", async () => {
    const next = await show(without({ type: "all_off" }))
    await hold()
    await next({ ...DRAFT, composer: SETTLED, failed: true })
    await next({ ...DRAFT, composer: SETTLED, ready: true })
    expect(send).not.toHaveBeenCalled()
  })

  it("brings up the card the agent guide stood in for", async () => {
    const guided = { ...without({ type: "all_off" }), guided: true }
    await show(guided)
    expect(needed.card).toBeNull()
    await hold()
    expect(buttons()).toContain("Turn Work on again")
  })
})
