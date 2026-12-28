import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type {
  ConversationStop,
  KindSources,
  OutReason,
  StopAnswered,
  StopOffer,
  SwitchOption,
} from "@/lib/agent-contract"
import { CONVERSATION_STOP_CHANGED_EVENT } from "@/lib/api/sources"
import { resetConversationStopsForTest } from "@/stores/conversation-stops-store"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import { ConversationStopCard } from "./conversation-stop-card"
import type { FixHandlers } from "./source-fixes"

const h = vi.hoisted(() => ({
  stop: null as ConversationStop | null,
  gone: undefined as OutReason | undefined,
  options: [] as SwitchOption[],
  answer: vi.fn(),
  handlers: new Map<string, (payload: unknown) => void>(),
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() },
  /** The last fix asked for, and whom to tell. */
  fix: null as { what: string; id?: string; tell: FixHandlers } | null,
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: async () => h.stop,
  listConversationStops: async () => [],
  answerStop: h.answer,
}))
vi.mock("@/lib/api/conversation-source", () => ({
  getSwitchOptions: async () => h.options,
}))
vi.mock("@/stores/conversation-source-store", () => ({
  useConversationSource: () => ({ instance: "codex@work", gone: h.gone }),
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: () => new Promise(() => {}),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: (event: string, handler: (payload: unknown) => void) => {
    h.handlers.set(event, handler)
    return Promise.resolve(() => {})
  },
  onTransportReconnect: () => null,
}))
// What the list of the others says of each comes from the usage reports.
vi.mock("@/components/chat/source-menu/use-source-items", () => ({
  useSourceItems: () => ({ items: [], now: 0 }),
}))
// Its dialogs are the settings' own; here, what is asked of them and what
// follows (`source-fixes.test.tsx`).
vi.mock("./source-fixes", () => {
  const ask = (what: string) => (id: string, tell: FixHandlers) => {
    h.fix = { what, id, tell }
  }
  const fixes = {
    dialogs: null,
    busy: false,
    add: (tell: FixHandlers) => {
      h.fix = { what: "add", tell }
    },
    addFound: vi.fn(),
    signIn: ask("signIn"),
    changeKey: ask("changeKey"),
    turnOn: ask("turnOn"),
    useAlways: vi.fn(),
    folder: vi.fn(),
  }
  return { useSourceFixes: () => fixes }
})
vi.mock("@/components/chat/source-menu/source-model-dialog", () => ({
  SourceModelDialog: ({
    source,
    onPicked,
  }: {
    source: string
    onPicked: (model: string) => void
  }) => (
    <button type="button" onClick={() => onPicked("glm-5.2")}>
      model for {source}
    </button>
  ),
}))

const KINDS: KindSources[] = testKinds(
  testSource("codex@work", "Work"),
  testSource("codex@home", "Home", { auto_use: false }),
  testSource("codex@new", "New")
)
const TO_HOME: StopOffer = { instance: "codex@home", carried: "native" }
const OTHER = { conversation_id: 6, attempt_id: "b1" }

function stopOf(more: Partial<ConversationStop> = {}): ConversationStop {
  return {
    conversation_id: 5,
    attempt_id: "a1",
    instance: "codex@work",
    reason: "usage_limit",
    phase: "asking",
    offers: [TO_HOME],
    ...more,
  }
}

async function show() {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ConversationStopCard conversationId={5} agentType="codex" folderId={7} />
    </NextIntlClientProvider>
  )
  await act(async () => {})
}
const card = () => document.querySelector("[data-slot='stop-card']")
/** The stop is another one by now, and the backend says so. */
async function change(stop: ConversationStop | null) {
  h.stop = stop
  await act(async () =>
    h.handlers.get(CONVERSATION_STOP_CHANGED_EVENT)?.({ conversation_id: 5 })
  )
}
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })
const done = (own: Partial<StopAnswered> = {}, ...rest: StopAnswered[]) => [
  { conversation_id: 5, done: true, ...own },
  ...rest,
]

beforeEach(() => {
  h.stop = stopOf()
  h.gone = undefined
  h.options = []
  h.fix = null
  h.answer.mockReset().mockResolvedValue(done())
  for (const say of Object.values(h.toast)) say.mockReset()
  useSourcesStore.setState({ kinds: KINDS })
})
afterEach(() => {
  cleanup()
  resetConversationStopsForTest()
  resetSourcesForTest()
})

it("is nothing over a conversation that isn't stopped", async () => {
  h.stop = null
  await show()
  expect(card()).toBeNull()
})

describe("answering", () => {
  it("answers this stop, and goes once it went on", async () => {
    await show()
    h.answer.mockImplementation(async () => {
      h.stop = null
      return done()
    })
    await press("Switch to Home and continue")
    expect(h.answer).toHaveBeenCalledExactlyOnceWith({
      conversationId: 5,
      attemptId: "a1",
      action: { type: "switch", to: "codex@home" },
      remember: false,
      others: undefined,
    })
    expect(card()).toBeNull()
    expect(h.toast.success).not.toHaveBeenCalled()
  })

  it("takes no second answer while the first is on its way", async () => {
    let finish: (value: StopAnswered[]) => void = () => {}
    h.answer.mockReturnValue(
      new Promise<StopAnswered[]>((resolve) => {
        finish = resolve
      })
    )
    await show()
    await press("Switch to Home and continue")
    expect(screen.getByText("Switching to Home…")).toBeVisible()
    expect(screen.queryByRole("button")).toBeNull()
    h.stop = null
    await act(async () => finish(done()))
    expect(card()).toBeNull()
  })

  it("follows an answer given on another device", async () => {
    await show()
    await change(
      stopOf({ phase: "taken", answer: { type: "switch", to: "codex@home" } })
    )
    expect(screen.getByText("Switching to Home…")).toBeVisible()
  })

  it("says so when somebody else was first", async () => {
    h.answer.mockResolvedValue(done({ done: false }))
    await show()
    await press("Try again")
    expect(h.toast.info).toHaveBeenCalledWith(
      enMessages.StopCard.answeredElsewhere
    )
  })

  it("keeps asking with why it didn't work", async () => {
    h.answer.mockResolvedValue(done({ done: false, error: "No model there" }))
    await show()
    await press("Switch to Home and continue")
    expect(screen.getByRole("alert")).toHaveTextContent("No model there")
    // The next stop is another matter.
    await change(stopOf({ attempt_id: "a2" }))
    expect(screen.queryByRole("alert")).toBeNull()
  })
})

describe("what is ticked", () => {
  it("answers the others too and says how many went along", async () => {
    h.stop = stopOf({ offers: [{ ...TO_HOME, others: [OTHER] }] })
    h.answer.mockResolvedValue(
      done(
        {},
        { conversation_id: 6, done: true },
        { conversation_id: 8, done: false, error: "No model there" }
      )
    )
    await show()
    fireEvent.click(screen.getByLabelText(/^Do the same/))
    await press("Switch 2 conversations to Home and continue")
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({ others: [OTHER] })
    expect(h.toast.success).toHaveBeenCalledWith(
      "1 other conversation went to Home too"
    )
    expect(h.toast.error).toHaveBeenCalledWith(
      "1 other conversation couldn’t go on. It says why when you open it."
    )
  })

  it("says what was saved, and that Home is now used automatically", async () => {
    await show()
    fireEvent.click(screen.getByLabelText("Always do this from now on"))
    await press("Switch to Home and continue")
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({ remember: true })
    expect(h.toast.success).toHaveBeenCalledExactlyOnceWith(
      "Saved: from now on it switches by itself when one is used up. Home is now used automatically too."
    )
  })

  it("says that what it saved is paid by use", async () => {
    useSourcesStore.setState({
      kinds: testKinds(
        testSource("codex@work", "Work"),
        testSource("codex@home", "Home", {
          source_type: "provider",
          provider: { id: 3, name: "Home", billing: "metered" },
        })
      ),
    })
    await show()
    fireEvent.click(screen.getByLabelText("Always do this from now on"))
    await press("Switch to Home and continue (pay per use)")
    expect(h.toast.success).toHaveBeenCalledExactlyOnceWith(
      enMessages.StopCard.saved.switch,
      { description: "Home is paid by use" }
    )
  })

  it("saves nothing for an answer that is no rule", async () => {
    await show()
    fireEvent.click(screen.getByLabelText("Always do this from now on"))
    await press("Try again")
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({ remember: false })
    expect(h.toast.success).not.toHaveBeenCalled()
  })
})

describe("putting the source right from the card", () => {
  it.each([
    ["signed_out", "Sign in again", "signIn"],
    ["turned_off", "Turn it on again", "turnOn"],
  ] as const)("%s: goes on once it is", async (reason, button, what) => {
    h.stop = stopOf({ reason })
    await show()
    await press(button)
    expect(h.fix).toMatchObject({ what, id: "codex@work" })
    expect(h.answer).not.toHaveBeenCalled()
    await act(async () => h.fix?.tell.onFixed("codex@work"))
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({
      attemptId: "a1",
      action: { type: "retry" },
    })
  })

  it("stays as it was when that is given up, and says why it failed", async () => {
    h.stop = stopOf({ reason: "signed_out" })
    await show()
    await press("Sign in again")
    await act(async () => h.fix?.tell.onGivenUp?.())
    expect(h.answer).not.toHaveBeenCalled()
    expect(screen.queryByRole("alert")).toBeNull()
    await act(async () => h.fix?.tell.onGivenUp?.("The browser didn't open"))
    expect(screen.getByRole("alert")).toHaveTextContent(
      "The browser didn't open"
    )
  })

  it("goes on with one just added, on the model it has for that", async () => {
    h.stop = stopOf({ offers: [] })
    h.options = [{ instance: "codex@new", carried: "full", model: "glm-5.2" }]
    await show()
    await press("Add connection")
    await act(async () => h.fix?.tell.onFixed("codex@new"))
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({
      action: { type: "switch", to: "codex@new", model: "glm-5.2" },
    })
  })

  it("asks for the model first where nothing says it", async () => {
    h.stop = stopOf({ offers: [] })
    h.options = [{ instance: "codex@new", carried: "full" }]
    await show()
    await press("Add connection")
    await act(async () => h.fix?.tell.onFixed("codex@new"))
    expect(h.answer).not.toHaveBeenCalled()
    await press("model for codex@new")
    expect(h.answer.mock.calls[0]?.[0]).toMatchObject({
      action: { type: "switch", to: "codex@new", model: "glm-5.2" },
    })
  })
})

describe("a dialog that is done after its stop was over", () => {
  it("answers nothing that stopped since", async () => {
    h.stop = stopOf({ reason: "signed_out" })
    await show()
    await press("Sign in again")
    await change(stopOf({ attempt_id: "a2", instance: "codex@home" }))
    await act(async () => h.fix?.tell.onFixed("codex@work"))
    expect(h.answer).not.toHaveBeenCalled()
    // Nor does it say there why it failed.
    await act(async () => h.fix?.tell.onGivenUp?.("The browser didn't open"))
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("nor goes on with the one that was added, or a model for it", async () => {
    h.options = [{ instance: "codex@new", carried: "full" }]
    h.stop = stopOf({ offers: [] })
    await show()
    await press("Add connection")
    await act(async () => h.fix?.tell.onFixed("codex@new"))
    await change(stopOf({ attempt_id: "a2" }))
    await press("model for codex@new")
    expect(h.answer).not.toHaveBeenCalled()
  })
})

it("asks again before the others go to one that was added", async () => {
  h.options = [{ instance: "codex@new", carried: "native", same_model: true }]
  h.stop = stopOf({
    offers: [
      { ...TO_HOME, others: [OTHER] },
      { instance: "codex@new", carried: "native" },
    ],
  })
  await show()
  fireEvent.click(screen.getByLabelText(/^Do the same/))
  await press("Other")
  await press("Add connection")
  await act(async () => h.fix?.tell.onFixed("codex@new"))
  expect(h.answer).not.toHaveBeenCalled()
  // None of the others could go there.
  expect(screen.queryByLabelText(/^Do the same/)).toBeNull()
  await press("Switch to New and continue")
  expect(h.answer.mock.calls[0]?.[0]).toMatchObject({
    action: { type: "switch", to: "codex@new" },
    others: undefined,
  })
})

it("doesn't offer to wait for one that is gone", async () => {
  h.gone = "removed"
  h.stop = stopOf({ until: new Date(Date.now() + 3_600_000).toISOString() })
  await show()
  expect(
    screen.getByText("“Work”, which this conversation used, was removed")
  ).toBeVisible()
  expect(
    screen.getAllByRole("button").map((b) => b.textContent || b.title)
  ).toEqual(["Continue with Home", "Don’t continue"])
})
