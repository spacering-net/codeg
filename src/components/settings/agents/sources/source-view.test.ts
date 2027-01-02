import { describe, expect, it } from "vitest"

import {
  DEFAULT_SOURCE_POLICY,
  type PickOutcome,
  type SourcePolicy,
  type SourceSummary,
  type WhenOut,
} from "@/lib/agent-contract"
import type { UsageWindow } from "@/lib/types"

import {
  afterLine,
  asksAboutUse,
  billingOf,
  firstShutOut,
  inOrder,
  itemsOf,
  moved,
  ownBefore,
  quotaIsRead,
  startLine,
  takesOwnAlong,
  type SourceItem,
} from "./source-view"
import { claude, fiveHours, ready, source, usage } from "./test-fixtures"

const NOW = Date.parse("2026-12-26T10:00:00Z")
const LATER = "2026-12-26T14:30:00.000Z"

const WORK = source("claude_code@work", { account: "me@work.example" })
const HOME = source("claude_code@home", { account: "me@home.example" })
/** A service with models of its own, in Claude Code's form. */
const ZHIPU = source("claude_code@zhipu", {
  source_type: "provider",
  account_mode: undefined,
  provider: { id: 3, name: "Zhipu", model: JSON.stringify({ main: "glm-5" }) },
})

function items(
  sources: SourceSummary[],
  windows: Record<string, UsageWindow[]> = {}
): SourceItem[] {
  return itemsOf(claude(sources), {
    snapshots: sources.map(({ id }) => ready(id)),
    usage: usage(windows),
    now: NOW,
    label: ({ id }) => id,
  })
}

function policy(when_out: WhenOut): SourcePolicy {
  return { ...DEFAULT_SOURCE_POLICY, when_out }
}

describe("itemsOf", () => {
  it("says beside the name what the name doesn't", () => {
    const [work, zhipu, key] = itemsOf(
      claude([
        WORK,
        ZHIPU,
        source("claude_code@key", { key_hint: "a1b2", account: undefined }),
      ]),
      {
        snapshots: [],
        usage: null,
        now: NOW,
        // Its account is its name already.
        label: ({ id, account }) => account ?? id,
      }
    )
    expect(work.sub).toBeNull()
    expect(zhipu.sub).toBe("glm-5")
    expect(key.sub).toBe("…a1b2")
  })

  it("doesn't say the end of a key again that names it", () => {
    const key = source("codex", { source_type: "own", key_hint: "77c1" })
    const [item] = itemsOf(claude([key]), {
      snapshots: [],
      usage: null,
      now: NOW,
      label: () => "API key …77c1",
    })
    expect(item.sub).toBeNull()
  })

  it("shows the model a new conversation starts with, once it is chosen", () => {
    const [zhipu] = items([{ ...ZHIPU, default_model: "glm-5-air" }])
    expect(zhipu.sub).toBe("glm-5-air")
  })

  it("reads each one's limits and how it stands", () => {
    const [work, home] = items([WORK, HOME], {
      [WORK.id]: [fiveHours(100, LATER)],
    })
    expect(work.status).toEqual({ type: "used_up", until: LATER })
    expect(work.report).not.toBeNull()
    expect(home.status).toEqual({ type: "ready" })
    expect(home.report).toBeNull()
  })
})

describe("what a source is", () => {
  const own = source("claude_code", {
    source_type: "own",
    account_mode: undefined,
  })

  it("is let in again from Codeg where it can be, in the list's order", () => {
    const ownKey = { ...own, by_key: true }
    const off = { ...WORK, enabled: undefined }
    expect(firstShutOut(claude([ownKey, off, ZHIPU, HOME]))).toBe(ZHIPU)
    expect(firstShutOut(claude([ownKey, off]))).toBe(ownKey)
    expect(firstShutOut(claude([off]))).toBeNull()
  })

  it("charges by use for a key, and as its provider says", () => {
    expect(billingOf(WORK)).toBeNull()
    expect(billingOf({ ...own, by_key: true })).toBe("metered")
    // Nobody knows which of its plans a Zhipu key is from.
    expect(billingOf(ZHIPU)).toBeNull()
    const provider = { id: 3, name: "DeepSeek", preset_id: "deepseek" }
    expect(billingOf({ ...ZHIPU, provider })).toBe("metered")
    const plan = { ...provider, billing: "plan" as const }
    expect(billingOf({ ...ZHIPU, provider: plan })).toBe("plan")
  })
})

describe("quotaIsRead", () => {
  it("takes one source whose limits are known", () => {
    expect(quotaIsRead(items([WORK, ZHIPU]))).toBe(false)
    const read = items([WORK, ZHIPU], { [WORK.id]: [fiveHours(10)] })
    expect(quotaIsRead(read)).toBe(true)
  })
})

describe("startLine", () => {
  const both = items([WORK, HOME])
  const line = (next: PickOutcome) => startLine(next, both)

  it("names the one that is picked", () => {
    const next = claude([HOME]).next
    expect(line(next)).toEqual({ type: "picked", item: both[1] })
  })

  it("names those that are only used when picked", () => {
    const names = [WORK.id, HOME.id]
    const asks: PickOutcome = { type: "ask_user", candidates: names }
    expect(line(asks)).toEqual({ type: "ask", names })
  })

  it("says why nothing can be picked, except when nothing is there", () => {
    const why = (type: "all_off" | "not_set_up" | "sign_in_needed") =>
      line({ type: "no_source", why: { type } })
    expect(why("all_off")).toEqual({ type: "all_off" })
    expect(why("sign_in_needed")).toEqual({ type: "none" })
    expect(why("not_set_up")).toBeNull()
    expect(line({ type: "unknown" })).toBeNull()
  })

  it("names none whose provider has no address for the agent", () => {
    const lost = { ...ZHIPU, no_address: true }
    const now = items([lost, HOME])
    const candidates = [lost.id, HOME.id]
    expect(startLine(claude([lost]).next, now)).toEqual({ type: "none" })
    expect(startLine({ type: "ask_user", candidates }, now)).toEqual({
      type: "ask",
      names: [HOME.id],
    })
  })
})

describe("afterLine", () => {
  const after = (
    when_out: WhenOut,
    sources: SourceSummary[],
    windows: Record<string, UsageWindow[]> = {},
    byLeft: string[] = []
  ) => {
    const [from, ...others] = items(sources, windows)
    return afterLine(from, [from, ...others], policy(when_out), NOW, byLeft)
  }

  it("goes to the next one that is used automatically, or asks about it", () => {
    const byHand = { ...HOME, auto_use: false }
    const third = source("claude_code@third")
    expect(after("switch_in_order", [WORK, byHand, third])).toMatchObject({
      type: "switch",
      to: { source: { id: third.id } },
    })
    expect(after("ask", [WORK, HOME])).toMatchObject({
      type: "ask",
      to: { source: { id: HOME.id } },
    })
  })

  it("only asks about one that is not used automatically", () => {
    const byHand = { ...HOME, auto_use: false }
    expect(after("switch_in_order", [WORK, byHand])).toMatchObject({
      type: "ask",
      to: { source: { id: HOME.id } },
    })
  })

  it("asks about a service whose model isn't chosen for that yet", () => {
    expect(after("switch_in_order", [WORK, ZHIPU])).toMatchObject({
      type: "ask",
      to: { source: { id: ZHIPU.id } },
    })
    const chosen = { ...ZHIPU, fallback_model: "glm-5" }
    expect(after("switch_in_order", [WORK, chosen])).toMatchObject({
      type: "switch",
      to: { source: { id: ZHIPU.id } },
    })
  })

  it("takes the one the backend says has the most left, and none that is used up", () => {
    const third = source("claude_code@third")
    const fourth = source("claude_code@fourth")
    // A few percent don't count, but how many use it does: the backend knows.
    const windows = {
      [HOME.id]: [fiveHours(22, LATER)],
      [third.id]: [fiveHours(25, LATER)],
      [fourth.id]: [fiveHours(100, LATER)],
    }
    const all = [WORK, fourth, HOME, third]
    const byLeft = [WORK.id, third.id, HOME.id, fourth.id]
    expect(after("switch_most_left", all, windows, byLeft)).toMatchObject({
      to: { source: { id: third.id } },
    })
    const usedUpFirst = [fourth.id, HOME.id, third.id]
    expect(after("switch_most_left", all, windows, usedUpFirst)).toMatchObject({
      to: { source: { id: HOME.id } },
    })
    expect(after("switch_in_order", all, windows)).toMatchObject({
      to: { source: { id: HOME.id } },
    })
  })

  it("says so when there is no other one", () => {
    const off = { ...HOME, enabled: false }
    expect(after("switch_in_order", [WORK, off])).toEqual({
      type: "nothing_else",
    })
    const lost = { ...ZHIPU, fallback_model: "glm-5", no_address: true }
    expect(after("switch_in_order", [WORK, lost])).toEqual({
      type: "nothing_else",
    })
  })

  it("waits for the reset, which a key paid by use doesn't have", () => {
    const windows = { [WORK.id]: [fiveHours(80, LATER)] }
    expect(after("wait_for_reset", [WORK, HOME], windows)).toEqual({
      type: "wait",
      until: LATER,
    })
    expect(after("wait_for_reset", [WORK, HOME])).toEqual({
      type: "wait",
      until: null,
    })
    const key = source("claude_code@key", { by_key: true })
    expect(after("wait_for_reset", [key, HOME])).toEqual({ type: "no_reset" })
    expect(after("stop", [WORK, HOME])).toEqual({ type: "stop" })
  })
})

describe("asksAboutUse", () => {
  const rule = (when_out: WhenOut, sources = [WORK, ZHIPU]) =>
    claude(sources, { policy: policy(when_out) })

  it("asks only when the answer changes something", () => {
    const byHand = { ...ZHIPU, auto_use: false }
    expect(asksAboutUse(rule("ask"), ZHIPU)).toBe(true)
    expect(asksAboutUse(rule("switch_in_order"), byHand)).toBe(true)
    expect(asksAboutUse(rule("switch_in_order"), ZHIPU)).toBe(false)
    expect(asksAboutUse(rule("wait_for_reset"), byHand)).toBe(false)
    expect(asksAboutUse(rule("stop"), byHand)).toBe(false)
    expect(asksAboutUse(rule("ask", [ZHIPU]), ZHIPU)).toBe(false)
  })

  it("asks about the second one, not about a third", () => {
    expect(asksAboutUse(rule("ask", [WORK, ZHIPU]), ZHIPU)).toBe(true)
    expect(asksAboutUse(rule("ask", [WORK, HOME, ZHIPU]), ZHIPU)).toBe(false)
  })
})

describe("takesOwnAlong", () => {
  const twin = { ...WORK, in_terminal: true }
  const own = source("claude_code", { source_type: "own", in_terminal: true })

  it("is so for the one that is the same as the agent's own settings", () => {
    expect(takesOwnAlong(claude([twin]), twin)).toBe(true)
    expect(takesOwnAlong(claude([WORK]), WORK)).toBe(false)
    expect(takesOwnAlong(claude([own]), own)).toBe(false)
  })

  it("isn't once those were removed before", () => {
    expect(takesOwnAlong(claude([twin], { removed: [own] }), twin)).toBe(false)
  })
})

describe("ownBefore", () => {
  const own = (more: Partial<SourceSummary>) =>
    source("claude_code", {
      source_type: "own",
      account_mode: undefined,
      ...more,
    })
  const before = (
    sources: SourceSummary[],
    more: Parameters<typeof claude>[1] = {}
  ) => ownBefore(claude(sources, more), items(sources))

  it("says how to have it all the same: kept first, or added again", () => {
    const key = own({ by_key: true, host: "relay.example" })
    expect(before([key, ZHIPU])).toEqual({
      name: "claude_code",
      keep: "as_provider",
    })
    const login = own({ account: "me@example.com" })
    expect(before([login, ZHIPU])?.keep).toBe("add_again")
  })

  it("promises nothing where that can't be done, or isn't known", () => {
    const key = own({ by_key: true, account: "me@example.com" })
    expect(before([key], { add: { login: true } })?.keep).toBeNull()
    const both = {
      protocols: ["openai_chat" as const],
      key: { env: "XAI_API_KEY" },
    }
    expect(before([key], { add: both })?.keep).toBeNull()
    expect(before([own({})])?.keep).toBeNull()
    // Its login isn't found again beside a key.
    const login = own({ account: "me@example.com" })
    expect(before([login], { kind: "gemini" })?.keep).toBeNull()
  })

  it("is nothing for an agent that keeps several providers itself", () => {
    const providers = own({ by_key: true })
    expect(before([providers, ZHIPU], { kind: "pi" })).toBeNull()
    expect(before([providers, ZHIPU], { kind: "open_code" })).toBeNull()
  })

  it("is nothing while the list doesn't show it", () => {
    expect(before([WORK, ZHIPU], { own_as: WORK.id })).toBeNull()
  })
})

describe("the order", () => {
  it("puts what it doesn't name last, as it was", () => {
    const list = [WORK, HOME, ZHIPU]
    const ids = (order: string[]) => inOrder(list, order).map(({ id }) => id)
    expect(ids([ZHIPU.id, WORK.id])).toEqual([ZHIPU.id, WORK.id, HOME.id])
    expect(ids([])).toEqual([WORK.id, HOME.id, ZHIPU.id])
  })

  it("moves one a place, and not past the ends", () => {
    const list = ["a", "b", "c"]
    expect(moved(list, "b", -1)).toEqual(["b", "a", "c"])
    expect(moved(list, "b", 1)).toEqual(["a", "c", "b"])
    expect(moved(list, "a", -1)).toEqual(list)
    expect(moved(list, "c", 1)).toEqual(list)
    expect(moved(list, "x", 1)).toEqual(list)
  })
})
