import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type {
  AgentSwitchOptions,
  ConversationSource,
  SwitchStart,
} from "@/lib/agent-contract"
import type { SwitchSourceInput } from "@/lib/api/conversation-source"
import {
  agentOfNextMessage,
  changeAgentPick,
  resetConversationSourcesForTest,
} from "@/stores/conversation-source-store"

import { useAgentSwitch, type AgentSwitch } from "./use-agent-switch"
import type { UseAgentToSetUpOptions } from "./use-agent-to-set-up"

const h = vi.hoisted(() => ({
  options: vi.fn(),
  read: vi.fn(),
  switchTo: vi.fn(),
  toast: { error: vi.fn() },
  notInstalled: [] as string[],
  /** What the agent shown is set up with. */
  setUp: null as unknown,
  ready: false,
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/api/conversation-source", () => ({
  getAgentSwitchOptions: h.options,
  getConversationSource: h.read,
  switchSource: h.switchTo,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/hooks/use-agent-availability", () => ({
  useNotInstalledAgents: () => h.notInstalled,
}))
// Tested beside it.
vi.mock("./use-agent-to-set-up", () => ({
  useAgentToSetUp: (options: UseAgentToSetUpOptions) => {
    h.setUp = options
    return {
      ready: options.agent !== null && h.ready,
      missing: options.agent && `${options.agent} lacks something`,
      dialogs: null,
    }
  },
}))

let at: AgentSwitch
function Surface({ id }: { id: number | null }) {
  const answer = useAgentSwitch({
    conversationId: id,
    rowAgent: "codex",
    loadedRow: null,
    folderId: 1,
  })
  useEffect(() => {
    at = answer
  })
  return answer.dialogs
}

const OPTIONS: AgentSwitchOptions = {
  agents: [
    {
      agent: "claude_code",
      instance: "claude_code",
      carried: "recent",
      start: { mode: "plan" },
    },
    { agent: "pi", instance: "pi", carried: "recent", asks_mode: true },
    { agent: "gemini" },
  ],
}
const on = (more: Partial<ConversationSource> = {}): ConversationSource => ({
  conversation_id: 5,
  instance: "codex",
  ...more,
})
const busy = (...tasks: string[]) => ({
  code: "source_busy",
  message: "busy",
  params: { tasks },
})
const notSwitched = (params: Record<string, unknown>) => ({
  code: "source_not_switched",
  message: "not switched",
  params: { to: "pi", ...params },
})

async function show(id: number | null = 5) {
  const view = render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Surface id={id} />
    </NextIntlClientProvider>
  )
  await act(async () => {})
  return view
}
async function open(id: number | null = 5) {
  const view = await show(id)
  await act(async () => at.picker.next?.onOpenChange(true))
  return view
}
const click = (agent: string) => act(async () => at.picker.onSelect(agent))
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })
const question = () => screen.queryByRole("alertdialog")
/** What the backend was asked for, in order. */
const asked = () =>
  h.switchTo.mock.calls.map((call) => call[0] as SwitchSourceInput)
const lastAsked = () => asked().slice(-1)[0]

beforeEach(() => {
  resetConversationSourcesForTest()
  h.notInstalled = []
  h.ready = false
  h.toast.error.mockReset()
  h.read.mockReset().mockResolvedValue(on())
  h.options.mockReset().mockResolvedValue(OPTIONS)
  h.switchTo
    .mockReset()
    .mockImplementation(async ({ to, model, start }: SwitchSourceInput) =>
      on(to === "codex" ? {} : { next: { instance: to, model, start } })
    )
})
afterEach(() => cleanup())

describe("a click on an agent", () => {
  it("picks one that can be used, and takes that back at the one in use", async () => {
    await open()
    expect(at.picker).toMatchObject({
      locked: false,
      next: { inUse: "codex", notReady: ["gemini"], pending: null },
    })
    await click("claude_code")
    expect(at).toMatchObject({
      composerAgent: "claude_code",
      sessionAgent: "codex",
      held: false,
      nextAgent: { instance: "claude_code" },
      picker: { next: { pending: { carried: "recent", mode: null } } },
    })
    expect(at.onSendHeld).toBeUndefined()

    await click("codex")
    expect(at).toMatchObject({
      composerAgent: "codex",
      nextAgent: null,
      picker: { next: { pending: null } },
    })
    expect(asked().map(({ to }) => to)).toEqual(["claude_code", "codex"])
  })

  it("says nothing of what goes along where there is nothing yet", async () => {
    h.options.mockResolvedValue({
      agents: [{ agent: "pi", instance: "pi", carried: "native" }],
    })
    await open()
    await click("pi")
    expect(at.picker.next?.pending).toEqual({ carried: null, mode: null })
  })

  it("only shows one that can't, until another click or the panel closes", async () => {
    h.notInstalled = ["pi"]
    await open()
    for (const agent of ["gemini", "pi"]) {
      await click(agent)
      expect(at.picker.next?.shown).toEqual({
        agent,
        missing: `${agent} lacks something`,
        onSwitch: null,
      })
      expect(at.composerAgent).toBe("codex")
    }
    await click("codex")
    expect(at.picker.next?.shown).toBeNull()
    await click("gemini")
    await act(async () => at.picker.next?.onOpenChange(false))
    expect(at.picker.next?.shown).toBeNull()
    expect(h.switchTo).not.toHaveBeenCalled()
  })

  it("has a way there once it can be used after all", async () => {
    await open()
    await click("gemini")
    h.options.mockResolvedValue({
      agents: [{ agent: "gemini", instance: "gemini" }],
    })
    h.ready = true
    const { readOptions } = h.setUp as UseAgentToSetUpOptions
    await act(async () => readOptions())
    await act(async () => at.picker.next?.shown?.onSwitch?.())
    expect(at.composerAgent).toBe("gemini")
    expect(at.picker.next?.shown).toBeNull()
  })

  it("shows the one that turns out not to be ready", async () => {
    // Clicked before it is read what there is to pick.
    let answer = () => {}
    h.options.mockReturnValue(
      new Promise((resolve) => {
        answer = () => resolve(OPTIONS)
      })
    )
    await open()
    await click("gemini")
    expect(at.composerAgent).toBe("gemini")
    await act(async () => answer())
    expect(at.composerAgent).toBe("codex")
    expect(at.picker.next?.shown?.agent).toBe("gemini")
  })

  it("shows nothing of that over a later click", async () => {
    h.notInstalled = ["pi"]
    let answer = () => {}
    h.options.mockReturnValue(
      new Promise((resolve) => {
        answer = () => resolve(OPTIONS)
      })
    )
    await open()
    await click("gemini")
    await click("pi")
    await act(async () => answer())
    expect(at.picker.next?.shown?.agent).toBe("pi")
  })

  it("says why it didn't work, and is back at the one in use", async () => {
    await open()
    h.switchTo.mockRejectedValueOnce(new Error("offline"))
    await click("claude_code")
    expect(at.composerAgent).toBe("codex")
    expect(h.toast.error).toHaveBeenCalledExactlyOnceWith(
      "Couldn't switch to Claude Code",
      { description: "offline" }
    )
  })

  it("asks before work in the background ends", async () => {
    await open()
    h.switchTo.mockRejectedValueOnce(busy("npm run dev"))
    await click("claude_code")
    expect(question()).toHaveTextContent(
      "Switching to Claude Code stops what is still running: npm run dev"
    )
    expect(at.picker.next?.panel).toEqual({ open: false })
    expect(at.held).toBe(true)
    await press("Cancel")
    expect(at).toMatchObject({ composerAgent: "codex", held: false })

    h.switchTo.mockRejectedValueOnce(busy("npm run dev"))
    await click("claude_code")
    await press("Stop and switch")
    expect(at.composerAgent).toBe("claude_code")
    expect(lastAsked()).toMatchObject({
      to: "claude_code",
      stopBackgroundWork: true,
    })
    expect(h.toast.error).not.toHaveBeenCalled()
  })
})

describe("a conversation that stays with its agent", () => {
  it("is locked where the backend says so, or can't say", async () => {
    h.options.mockResolvedValue({ refused: "assistant" })
    const { unmount } = await open()
    expect(at.picker.locked).toBe(true)
    unmount()
    resetConversationSourcesForTest()
    h.options.mockRejectedValue(new Error("unknown command"))
    await open()
    expect(at.picker.locked).toBe(true)
  })

  it("is locked before there is one", async () => {
    await open(null)
    expect(at.picker.locked).toBe(true)
    expect(h.options).not.toHaveBeenCalled()
  })
})

describe("an agent whose mode the user has to settle", () => {
  const send = vi.fn()
  beforeEach(() => send.mockReset())

  it("holds a message, and opens the panel at it instead", async () => {
    await open()
    await click("pi")
    expect(at.picker.next?.pending?.mode).toMatchObject({
      startedIn: null,
      agreed: false,
    })
    expect(at).toMatchObject({ waitsInSettings: true, held: true })
    await act(async () => at.onSendHeld?.(send))
    expect(at.picker.next?.panel).toEqual({ open: true })

    await act(async () => at.picker.next?.pending?.mode?.onAgree())
    expect(lastAsked()).toMatchObject({
      to: "pi",
      start: { unlisted_ok: true },
    })
    expect(at.picker.next?.pending?.mode?.agreed).toBe(true)
    expect(at.held).toBe(false)
    expect(at.onSendHeld).toBeUndefined()
  })

  it("is settled by a mode picked for it", async () => {
    await open()
    await click("pi")
    await act(async () => {
      await changeAgentPick(5, { mode: "ask" })
    })
    expect(at.picker.next?.pending?.mode).toBeNull()
    expect(at.held).toBe(false)
  })
})

describe("a pick made before the page was opened", () => {
  const send = vi.fn()
  /** What the agents are asked for, answered by the test. */
  let answers: ((options: AgentSwitchOptions | Error) => void)[]
  beforeEach(() => {
    send.mockReset()
    answers = []
    h.options.mockImplementation(
      () =>
        new Promise((resolve, reject) => {
          answers.push((options) =>
            options instanceof Error ? reject(options) : resolve(options)
          )
        })
    )
  })
  async function reopen(instance: string, start?: SwitchStart) {
    h.read.mockResolvedValue(on({ next: { instance, start } }))
    await show()
  }
  const answer = (options: AgentSwitchOptions | Error) =>
    act(async () => answers.shift()?.(options))
  const pressSend = () => act(async () => at.onSendHeld?.(send))

  it("sends once it is known that there is nothing to say, and only once", async () => {
    await reopen("claude_code")
    expect(at).toMatchObject({
      composerAgent: "claude_code",
      held: true,
      waitsInSettings: false,
    })
    await pressSend()
    await pressSend()
    expect(send).not.toHaveBeenCalled()
    await answer(OPTIONS)
    expect(send).toHaveBeenCalledOnce()
    expect(at.held).toBe(false)
    expect(at.onSendHeld).toBeUndefined()
  })

  it("opens the settings instead where a mode has to be picked", async () => {
    await reopen("pi")
    await pressSend()
    expect(at.picker.next?.panel).toBeNull()
    await answer(OPTIONS)
    expect(at.picker.next?.panel).toEqual({ open: true })
    expect(at.waitsInSettings).toBe(true)
    expect(send).not.toHaveBeenCalled()
  })

  it("doesn't send to another one picked meanwhile", async () => {
    await reopen("claude_code")
    await pressSend()
    await act(async () => at.nextAgent?.onPick("pi"))
    await answer(OPTIONS)
    expect(at.composerAgent).toBe("pi")
    await click("codex")
    expect(at.held).toBe(false)
    expect(send).not.toHaveBeenCalled()
  })

  it("nor to another source of the same one", async () => {
    await reopen("claude_code@work")
    await pressSend()
    await act(async () => at.nextAgent?.onPick("claude_code@personal"))
    await answer(OPTIONS)
    // Read once more since the pick.
    await answer(OPTIONS)
    expect(at).toMatchObject({
      held: false,
      nextAgent: { instance: "claude_code@personal" },
    })
    expect(send).not.toHaveBeenCalled()
  })

  it("says that it couldn't be read, and reads it again", async () => {
    await reopen("claude_code")
    await pressSend()
    await answer(new Error("offline"))
    expect(at).toMatchObject({ held: true, waitsInSettings: true })
    expect(at.picker.next).toMatchObject({
      panel: { open: true },
      pending: { mode: null, unread: { retrying: false } },
    })
    // Which reads it, too.
    await answer(new Error("offline"))
    expect(at.waitsInSettings).toBe(true)
    // The pick can still be taken back.
    expect(at.picker.locked).toBe(false)

    await act(async () => at.picker.next?.pending?.unread?.onRetry())
    expect(at.picker.next?.pending?.unread?.retrying).toBe(true)
    await answer(OPTIONS)
    expect(at.picker.next?.pending?.unread).toBeUndefined()
    expect(at).toMatchObject({ held: false, waitsInSettings: false })
    // It was told instead: the user presses again.
    expect(send).not.toHaveBeenCalled()
  })

  it("asks nothing of one picked in a mode", async () => {
    await reopen("pi", { mode: "ask" })
    expect(at).toMatchObject({ composerAgent: "pi", held: false })
    expect(at.onSendHeld).toBeUndefined()
  })
})

describe("a message that didn't take the conversation along", () => {
  const again = vi.fn()
  const giveUp = vi.fn()
  /** Sends one: what it is refused with is told to the result. */
  const sendOne = () => {
    const takes = at.trackSend()
    return (error: unknown) => {
      let taken: boolean | undefined
      act(() => {
        taken = takes(error, { again, giveUp })
      })
      return taken
    }
  }
  const settled = () => act(async () => {})
  beforeEach(() => {
    again.mockReset()
    giveUp.mockReset()
  })

  it("is somebody else's matter when it was for the agent in use", async () => {
    await open()
    const refuse = sendOne()
    expect(refuse(notSwitched({ to: "codex@work" }))).toBe(false)
    expect(refuse(busy("npm run dev"))).toBe(false)
    expect(refuse(new Error("offline"))).toBe(false)
    // Whatever is picked since.
    await click("claude_code")
    expect(refuse(busy("npm run dev"))).toBe(false)
    expect(giveUp).not.toHaveBeenCalled()
  })

  it("goes out once the user agreed to stop the background work", async () => {
    await open()
    await click("claude_code")
    expect(sendOne()(busy("npm run dev"))).toBe(true)
    expect(at.held).toBe(true)
    await press("Stop and switch")
    expect(lastAsked()).toMatchObject({ stopBackgroundWork: true })
    expect(again).toHaveBeenCalledOnce()
    expect(giveUp).not.toHaveBeenCalled()
  })

  it("stands unsent when they didn't, or left", async () => {
    const { unmount } = await open()
    await click("claude_code")
    sendOne()(busy("npm run dev"))
    await press("Cancel")
    expect(giveUp).toHaveBeenCalledOnce()
    sendOne()(busy("npm run dev"))
    unmount()
    await settled()
    expect(giveUp).toHaveBeenCalledTimes(2)
    expect(again).not.toHaveBeenCalled()
  })

  it("stands unsent when nobody is left to ask", async () => {
    const { unmount } = await open()
    await click("claude_code")
    const refuse = sendOne()
    unmount()
    expect(refuse(busy("npm run dev"))).toBe(true)
    await settled()
    expect(giveUp).toHaveBeenCalledOnce()
    expect(again).not.toHaveBeenCalled()
  })

  it("goes nowhere else than it was sent", async () => {
    await open()
    // Taken back, and picked another, before the refusal is there.
    for (const instead of ["codex", "pi"]) {
      await click("claude_code")
      const refuse = sendOne()
      await click(instead)
      expect(refuse(busy("npm run dev"))).toBe(true)
      await settled()
      expect(question()).toBeNull()
    }
    expect(giveUp).toHaveBeenCalledTimes(2)

    // And while the question is open: what is picked by then stays.
    for (const instead of ["codex", "pi"]) {
      await click("claude_code")
      sendOne()(busy("npm run dev"))
      await settled()
      await click(instead)
      await press("Stop and switch")
      expect(lastAsked()?.to).toBe(instead)
      expect(at.composerAgent).toBe(instead)
    }
    expect(giveUp).toHaveBeenCalledTimes(4)
    expect(again).not.toHaveBeenCalled()
  })

  it("sent right after the pick, waits for the one question about both", async () => {
    await open()
    let answer = () => {}
    h.switchTo.mockReturnValueOnce(
      new Promise((_, reject) => {
        answer = () => reject(busy("npm run dev"))
      })
    )
    await click("claude_code")
    const takes = at.trackSend()
    const goesTo = Promise.resolve(agentOfNextMessage(5))
    goesTo.catch((error: unknown) => takes(error, { again, giveUp }))
    await act(async () => answer())
    expect(screen.getAllByRole("alertdialog")).toHaveLength(1)
    expect(again).not.toHaveBeenCalled()
    await press("Stop and switch")
    expect(again).toHaveBeenCalledOnce()
    expect(giveUp).not.toHaveBeenCalled()
    expect(at.composerAgent).toBe("claude_code")
  })

  it("asks for the mode the agent began in, until something is changed", async () => {
    await open()
    await click("claude_code")
    const refuse = sendOne()
    expect(
      refuse(notSwitched({ to: "claude_code", why: "mode", mode: "auto" }))
    ).toBe(true)
    expect(giveUp).toHaveBeenCalledOnce()
    expect(at.picker.next).toMatchObject({
      panel: { open: true },
      pending: { mode: { startedIn: "auto", agreed: false } },
    })
    expect(at.held).toBe(true)
    // Agreeing is to that mode.
    await act(async () => at.picker.next?.pending?.mode?.onAgree())
    expect(lastAsked()?.start).toEqual({ mode: "auto", unlisted_ok: true })
    expect(at.held).toBe(false)
  })

  it("asks for no mode of one that isn't picked any more", async () => {
    await open()
    await click("pi")
    const refuse = sendOne()
    await click("claude_code")
    expect(refuse(notSwitched({ why: "mode", mode: "auto" }))).toBe(true)
    expect(giveUp).toHaveBeenCalledOnce()
    expect(at.picker.next).toMatchObject({
      panel: null,
      pending: { mode: null },
    })
  })

  it("leaves it to the message to say that the agent couldn't start", async () => {
    await open()
    await click("claude_code")
    const error = notSwitched({ to: "claude_code", message: "not signed in" })
    expect(sendOne()(error)).toBe(true)
    expect(giveUp).toHaveBeenCalledOnce()
    expect(h.toast.error).not.toHaveBeenCalled()
    // Still picked: another message tries again.
    expect(at).toMatchObject({ composerAgent: "claude_code", held: false })
  })

  it("stands unsent when the pick it was sent after had failed", async () => {
    await open()
    let answer = () => {}
    h.switchTo.mockReturnValueOnce(
      new Promise((_, reject) => {
        answer = () => reject(notSwitched({}))
      })
    )
    await click("pi")
    const refuse = sendOne()
    await act(async () => answer())
    expect(at.composerAgent).toBe("codex")
    expect(refuse(notSwitched({}))).toBe(true)
    expect(giveUp).toHaveBeenCalledOnce()
  })
})

it("sends nothing while nobody knows whether the message before arrived", async () => {
  h.read.mockResolvedValue(on({ unsettled: "pi" }))
  await open()
  expect(at.held).toBe(true)
  expect(at.onSendHeld).toBeDefined()
})
