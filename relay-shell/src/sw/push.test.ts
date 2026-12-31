// @vitest-environment node

import { describe, expect, it, vi } from "vitest"

import { LOCALES } from "../i18n/index.ts"
import {
  parseOpenConversation,
  type SwOpenConversationMessage,
} from "./protocol.ts"
import {
  buildNotification,
  handleNotificationClick,
  handleSubscriptionChange,
  parsePushPayload,
  planNotificationClick,
  readNotificationData,
  type ClickDeps,
  type ClickOwnerState,
  type ClickWindow,
  type PushPayload,
  type SubscriptionChangeDeps,
} from "./push.ts"
import { PUSH_TEXTS } from "./push-text.ts"

const ORIGIN = "https://h1.relay.example"

function payload(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    v: 1,
    hostId: "host-a",
    kind: "turn_complete",
    conversationId: 12,
    title: "Fix the login page",
    agent: "Claude Code",
    at: 1_765_000_000_000,
    ...overrides,
  })
}

function parsed(overrides: Record<string, unknown> = {}): PushPayload {
  const p = parsePushPayload(payload(overrides))
  if (!p) throw new Error("payload did not parse")
  return p
}

describe("parsePushPayload", () => {
  it("reads a complete payload", () => {
    expect(parsePushPayload(payload())).toEqual({
      hostId: "host-a",
      kind: "turn_complete",
      conversationId: 12,
      title: "Fix the login page",
      agent: "Claude Code",
      reason: null,
      source: null,
    })
  })

  it("reads a payload without content", () => {
    const p = parsePushPayload(
      JSON.stringify({
        v: 1,
        hostId: "host-a",
        kind: "permission_request",
        conversationId: 3,
        at: 1,
      })
    )
    expect(p).toMatchObject({ title: null, agent: null })
  })

  it("treats blank title and agent as absent", () => {
    expect(parsed({ title: "  ", agent: "" })).toMatchObject({
      title: null,
      agent: null,
    })
  })

  it("accepts a test push without a conversation", () => {
    expect(parsed({ kind: "test", conversationId: undefined })).toMatchObject({
      kind: "test",
      conversationId: null,
    })
  })

  it("rejects what it cannot read", () => {
    const bad = [
      null,
      "",
      "not json",
      "[]",
      "null",
      payload({ v: 2 }),
      payload({ hostId: "" }),
      payload({ hostId: 5 }),
      payload({ kind: "something_else" }),
      payload({ conversationId: undefined }),
      payload({ conversationId: "12" }),
      payload({ conversationId: 0 }),
      payload({ conversationId: 1.5 }),
    ]
    for (const text of bad) expect(parsePushPayload(text)).toBeNull()
  })
})

describe("push texts", () => {
  it("has every text in every Shell language", () => {
    const keys = Object.keys(PUSH_TEXTS.en).sort()
    for (const locale of LOCALES) {
      const texts = PUSH_TEXTS[locale]
      expect(Object.keys(texts).sort()).toEqual(keys)
      for (const value of Object.values(texts)) {
        expect(value.trim()).not.toBe("")
      }
    }
  })

  it("names the agent exactly where the agent texts expect it", () => {
    const withAgent = [
      "turnComplete",
      "permissionRequest",
      "questionRequest",
      "error",
    ] as const
    for (const locale of LOCALES) {
      const texts = PUSH_TEXTS[locale]
      for (const [key, value] of Object.entries(texts)) {
        const expected = (withAgent as readonly string[]).includes(key)
        expect(value.includes("{agent}"), `${locale}.${key}`).toBe(expected)
      }
    }
  })
})

describe("buildNotification", () => {
  it("shows the conversation's title and the agent's name", () => {
    const n = buildNotification(parsed(), ["en-US"])
    expect(n.title).toBe("Fix the login page")
    expect(n.options.body).toBe("Claude Code has finished responding")
    expect(n.options.tag).toBe("turn_complete12")
    expect(n.options.renotify).toBe(true)
    expect(n.options.data).toEqual({
      hostId: "host-a",
      conversationId: 12,
      kind: "turn_complete",
    })
  })

  it("alerts again for every event, replacing the last of its kind", () => {
    const kinds = [
      "turn_complete",
      "permission_request",
      "question_request",
      "error",
      "test",
    ]
    for (const kind of kinds) {
      const conversationId = kind === "test" ? undefined : 7
      const n = buildNotification(parsed({ kind, conversationId }), ["en"])
      expect(n.options.tag).toBe(kind + (conversationId ?? ""))
      // Browsers reject `renotify` on a notification without a tag.
      expect(n.options.renotify).toBe(true)
    }
  })

  it("words every kind of event", () => {
    const kinds = [
      "turn_complete",
      "permission_request",
      "question_request",
      "error",
    ]
    const bodies = kinds.map(
      (kind) => buildNotification(parsed({ kind }), ["en"]).options.body
    )
    expect(bodies).toEqual([
      "Claude Code has finished responding",
      "Claude Code needs your permission",
      "Claude Code is waiting for your answer",
      "Claude Code ran into an error",
    ])
  })

  it("uses generic words when the content is hidden", () => {
    const hidden = parsed({
      kind: "question_request",
      title: undefined,
      agent: undefined,
    })
    const n = buildNotification(hidden, ["en"])
    expect(n.title).toBe("Codeg")
    expect(n.options.body).toBe("An agent is waiting for your answer")
    expect(n.options.tag).toBe("question_request12")
    expect(JSON.stringify(n)).not.toContain("Claude")
  })

  it("speaks the device's language", () => {
    const hidden = parsed({ title: undefined, agent: undefined })
    const cases: [string[], string][] = [
      [["zh-CN"], "智能体已完成响应"],
      [["zh-Hant-TW"], "代理已完成回應"],
      [["ja-JP"], "エージェントの応答が完了しました"],
      [["ko"], "에이전트 응답이 완료되었습니다"],
      [["es-MX"], "Un agente ha terminado de responder"],
      [["de-AT"], "Ein Agent hat die Antwort abgeschlossen"],
      [["fr-CA"], "Un agent a terminé de répondre"],
      [["pt-BR"], "Um agente terminou de responder"],
      [["ar-EG"], "أنهى أحد الوكلاء الاستجابة"],
      [["ru-RU"], "Агент завершил ответ"],
      [["nl-NL", "de"], "Ein Agent hat die Antwort abgeschlossen"],
      [["nl-NL"], "An agent has finished responding"],
      [[], "An agent has finished responding"],
    ]
    for (const [languages, body] of cases) {
      expect(buildNotification(hidden, languages).options.body).toBe(body)
    }
    expect(buildNotification(parsed(), ["zh-CN"]).options.body).toBe(
      "Claude Code 已完成响应"
    )
  })

  it("says why a conversation stopped and asks how to go on", () => {
    const body = (overrides: Record<string, unknown>) =>
      buildNotification(
        parsed({ kind: "question_request", source: "Work", ...overrides }),
        ["en"]
      ).options.body
    expect(body({ reason: "usage_limit" })).toBe(
      "Work reached its usage limit. Choose how to go on"
    )
    expect(body({ reason: "no_balance" })).toBe(
      "Work has no balance left. Choose how to go on"
    )
    expect(body({ reason: "signed_out" })).toBe(
      "Work needs you to sign in again"
    )
    for (const reason of ["service_down", "key_refused", "something_new"]) {
      expect(body({ reason })).toBe(
        "Work can’t be used right now. Choose how to go on"
      )
    }
    // Hidden content leaves the name out.
    expect(
      body({ reason: "usage_limit", source: undefined, agent: undefined })
    ).toBe("A conversation stopped. Choose how to go on")
    // A question of the agent's stays one.
    expect(body({})).toBe("Claude Code is waiting for your answer")
  })

  it("names what stopped in every language that names it", () => {
    for (const locale of LOCALES) {
      const texts = PUSH_TEXTS[locale]
      for (const [key, value] of Object.entries(texts)) {
        const expected = key.startsWith("stop") && key !== "stopGeneric"
        expect(value.includes("{source}"), `${locale}.${key}`).toBe(expected)
      }
    }
  })

  it("inserts an agent name as it is", () => {
    const n = buildNotification(parsed({ agent: "$& $1" }), ["en"])
    expect(n.options.body).toBe("$& $1 has finished responding")
  })

  it("shows the test push", () => {
    const test = parsed({ kind: "test", conversationId: undefined })
    expect(buildNotification(test, ["zh-CN"])).toMatchObject({
      title: "Codeg",
      options: {
        body: "推送通知工作正常",
        tag: "test",
        data: { hostId: "host-a", conversationId: null, kind: "test" },
      },
    })
    expect(buildNotification(test, ["en"]).options.body).toBe(
      "Push notifications are working"
    )
  })

  it("still shows something for an unreadable push", () => {
    const n = buildNotification(null, ["fr"])
    expect(n.title).toBe("Codeg")
    expect(n.options.body).toBe(PUSH_TEXTS.fr.fallback)
    expect(n.options.tag).toBeUndefined()
    expect(n.options.renotify).toBeUndefined()
    expect(n.options.data).toEqual({
      hostId: null,
      conversationId: null,
      kind: null,
    })
  })
})

describe("readNotificationData", () => {
  it("reads back what the notification stored", () => {
    const data = buildNotification(parsed(), ["en"]).options.data
    expect(readNotificationData(data)).toEqual(data)
  })

  it("reads anything else as nothing", () => {
    const none = { hostId: null, conversationId: null, kind: null }
    for (const value of [null, undefined, "x", 3]) {
      expect(readNotificationData(value)).toEqual(none)
    }
    const wrong = { hostId: "", conversationId: -1, kind: "nope" }
    expect(readNotificationData(wrong)).toEqual(none)
  })
})

// ---------------------------------------------------------------------------
// Click

const SHELL: ClickWindow = {
  id: "shell-1",
  frameType: "top-level",
  url: `${ORIGIN}/`,
  focused: false,
}

function owner(hostId = "host-a", shellClientId = "shell-1"): ClickOwnerState {
  return { owner: { shellClientId, hostId, gen: 3 }, bindings: {} }
}

const DATA = {
  hostId: "host-a",
  conversationId: 12,
  kind: "turn_complete" as const,
}

const OPEN: SwOpenConversationMessage = {
  type: "codeg-open-conversation",
  v: 1,
  hostId: "host-a",
  conversationId: 12,
}

describe("planNotificationClick", () => {
  it("opens the conversation in the Shell window of the same computer", () => {
    expect(planNotificationClick(DATA, owner(), [SHELL])).toEqual({
      kind: "focus",
      clientId: "shell-1",
      message: OPEN,
      url: "/#open=host-a:12",
    })
  })

  it("opens a window at the conversation when none is open", () => {
    expect(planNotificationClick(DATA, owner(), [])).toEqual({
      kind: "open",
      url: "/#open=host-a:12",
    })
  })

  it("only brings the Shell forward for another computer", () => {
    expect(planNotificationClick(DATA, owner("host-b"), [SHELL])).toEqual({
      kind: "focus",
      clientId: "shell-1",
      message: null,
      url: "/",
    })
    expect(planNotificationClick(DATA, owner("host-b"), [])).toEqual({
      kind: "open",
      url: "/",
    })
  })

  it("only brings the Shell forward without a recorded owner", () => {
    const none: ClickOwnerState = { owner: null, bindings: {} }
    expect(planNotificationClick(DATA, none, [])).toEqual({
      kind: "open",
      url: "/",
    })
  })

  it("only brings the Shell forward for a test push", () => {
    const test = {
      hostId: "host-a",
      conversationId: null,
      kind: "test" as const,
    }
    expect(planNotificationClick(test, owner(), [SHELL])).toMatchObject({
      kind: "focus",
      message: null,
    })
    expect(planNotificationClick(test, owner(), [])).toEqual({
      kind: "open",
      url: "/",
    })
  })

  it("only brings the Shell forward for an unreadable push", () => {
    const none = { hostId: null, conversationId: null, kind: null }
    expect(planNotificationClick(none, owner(), [SHELL])).toMatchObject({
      kind: "focus",
      message: null,
    })
  })

  it("prefers the owner's tab, then a focused Shell tab", () => {
    const other = { ...SHELL, id: "shell-2", focused: true }
    const toOwner = planNotificationClick(DATA, owner(), [other, SHELL])
    expect(toOwner).toMatchObject({ clientId: "shell-1" })
    const ownerGone = owner("host-a", "gone")
    const toFocused = planNotificationClick(DATA, ownerGone, [SHELL, other])
    expect(toFocused).toMatchObject({ clientId: "shell-2", message: OPEN })
  })

  it("never picks an App page, a nested frame or the switched page", () => {
    const app = { ...SHELL, id: "app-tab", url: `${ORIGIN}/download` }
    const frame = { ...SHELL, id: "app-frame", frameType: "nested" }
    const switched = { ...SHELL, id: "old", url: `${ORIGIN}/__relay/switched` }
    const state = { ...owner("host-a", "gone"), bindings: { "app-tab": 3 } }
    const plan = planNotificationClick(DATA, state, [app, frame, switched])
    expect(plan).toEqual({ kind: "open", url: "/#open=host-a:12" })
  })
})

interface ClickLog {
  focused: string[]
  posted: [string, SwOpenConversationMessage][]
  opened: string[]
}

function clickDeps(
  state: ClickOwnerState,
  windows: ClickWindow[],
  options: { focusFails?: boolean; stateFails?: boolean } = {}
): { deps: ClickDeps; log: ClickLog } {
  const log: ClickLog = { focused: [], posted: [], opened: [] }
  const deps: ClickDeps = {
    state: async () => {
      if (options.stateFails) throw new Error("no database")
      return state
    },
    windows: async () => windows,
    focus: async (id) => {
      if (options.focusFails) throw new Error("not allowed")
      log.focused.push(id)
    },
    post: async (id, message) => {
      log.posted.push([id, message])
    },
    openWindow: async (url) => {
      log.opened.push(url)
    },
  }
  return { deps, log }
}

describe("handleNotificationClick", () => {
  it("focuses the Shell and asks it to open the conversation", async () => {
    const { deps, log } = clickDeps(owner(), [SHELL])
    await handleNotificationClick(DATA, deps)
    expect(log).toEqual({
      focused: ["shell-1"],
      posted: [["shell-1", OPEN]],
      opened: [],
    })
  })

  it("opens a window when no Shell is open", async () => {
    const { deps, log } = clickDeps(owner(), [])
    await handleNotificationClick(DATA, deps)
    expect(log).toEqual({
      focused: [],
      posted: [],
      opened: ["/#open=host-a:12"],
    })
  })

  it("only focuses for another computer", async () => {
    const { deps, log } = clickDeps(owner("host-b"), [SHELL])
    await handleNotificationClick(DATA, deps)
    expect(log).toEqual({ focused: ["shell-1"], posted: [], opened: [] })
  })

  it("only focuses for a test push", async () => {
    const { deps, log } = clickDeps(owner(), [SHELL])
    await handleNotificationClick(
      { hostId: "host-a", conversationId: null, kind: "test" },
      deps
    )
    expect(log).toEqual({ focused: ["shell-1"], posted: [], opened: [] })
  })

  it("opens a window when focusing fails", async () => {
    const { deps, log } = clickDeps(owner(), [SHELL], { focusFails: true })
    await handleNotificationClick(DATA, deps)
    expect(log).toEqual({
      focused: [],
      posted: [],
      opened: ["/#open=host-a:12"],
    })
  })

  it("forwards nothing when the owner cannot be read", async () => {
    const { deps, log } = clickDeps(owner(), [SHELL], { stateFails: true })
    await handleNotificationClick(DATA, deps)
    expect(log).toEqual({ focused: ["shell-1"], posted: [], opened: [] })
  })

  it("treats malformed notification data as a plain click", async () => {
    const { deps, log } = clickDeps(owner(), [])
    await handleNotificationClick("garbage", deps)
    expect(log.opened).toEqual(["/"])
  })
})

describe("parseOpenConversation", () => {
  it("reads the worker's message", () => {
    expect(parseOpenConversation(OPEN)).toEqual({
      hostId: "host-a",
      conversationId: 12,
    })
  })

  it("rejects anything else", () => {
    const bad: unknown[] = [
      null,
      { type: "revoked", v: 1, gen: 1 },
      { ...OPEN, hostId: "" },
      { ...OPEN, conversationId: "12" },
      { ...OPEN, conversationId: 0 },
    ]
    for (const value of bad) expect(parseOpenConversation(value)).toBeNull()
  })
})

describe("handleSubscriptionChange", () => {
  const KEY = new Uint8Array([4, 1, 2, 3]).buffer

  function changeDeps(fail: Partial<Record<"subscribe" | "mark", boolean>>) {
    const log: string[] = []
    const deps: SubscriptionChangeDeps = {
      subscribe: vi.fn(async (key: ArrayBuffer) => {
        log.push(`subscribe ${new Uint8Array(key).join(",")}`)
        if (fail.subscribe) throw new Error("denied")
        return {}
      }),
      mark: vi.fn(async () => {
        log.push("mark")
        if (fail.mark) throw new Error("no storage")
      }),
      announce: vi.fn(() => {
        log.push("announce")
      }),
    }
    return { deps, log }
  }

  const old = { options: { applicationServerKey: KEY } }

  it("records a new subscription for the page to report", async () => {
    const { deps, log } = changeDeps({})
    await handleSubscriptionChange(
      { oldSubscription: old, newSubscription: { endpoint: "https://x" } },
      deps
    )
    expect(log).toEqual(["mark", "announce"])
  })

  it("subscribes again under the old key when the browser did not", async () => {
    const { deps, log } = changeDeps({})
    await handleSubscriptionChange(
      { oldSubscription: old, newSubscription: null },
      deps
    )
    expect(log).toEqual(["subscribe 4,1,2,3", "mark", "announce"])
  })

  it("still records the change when subscribing fails or has no key", async () => {
    const failing = changeDeps({ subscribe: true })
    await handleSubscriptionChange(
      { oldSubscription: old, newSubscription: null },
      failing.deps
    )
    expect(failing.log).toEqual(["subscribe 4,1,2,3", "mark", "announce"])
    const keyless = changeDeps({})
    await handleSubscriptionChange(
      { oldSubscription: null, newSubscription: null },
      keyless.deps
    )
    expect(keyless.log).toEqual(["mark", "announce"])
  })

  it("never rejects", async () => {
    const { deps, log } = changeDeps({ mark: true })
    await expect(
      handleSubscriptionChange(
        { oldSubscription: null, newSubscription: {} },
        deps
      )
    ).resolves.toBeUndefined()
    expect(log).toEqual(["mark"])
  })
})
