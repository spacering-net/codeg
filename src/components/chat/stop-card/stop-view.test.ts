import { describe, expect, it } from "vitest"

import { testSource } from "@/components/agents/source-picker/test-fixtures"
import type {
  Failure,
  OutReason,
  StopOffer,
  StopRef,
} from "@/lib/agent-contract"

import {
  keyIsOurs,
  limitWords,
  resetsAt,
  stopButtons,
  tickHolds,
  timeLeft,
  type TickedOthers,
} from "./stop-view"

const NOW = Date.parse("2026-12-26T12:00:00Z")
const LATER = "2026-12-26T14:30:00Z"
const WORK = testSource("codex@work", "Work")
const HOME: StopOffer = { instance: "codex@home", carried: "native" }
const GLM: StopOffer = {
  instance: "codex@glm",
  carried: "full",
  model: "glm-5.2",
}

const VENDOR_KEY = testSource("codex@key", "Key", { by_key: true })
const PROVIDER = testSource("codex@glm", "GLM", {
  source_type: "provider",
  provider: { id: 3, name: "GLM" },
})

describe("the buttons of a stop", () => {
  /** Their kinds, best first. */
  const of = (
    reason: OutReason,
    source = WORK,
    stop: { until?: string; offers?: StopOffer[] } = { offers: [HOME, GLM] }
  ) => stopButtons(stop, reason, source, NOW).map(({ type }) => type)

  it.each<[OutReason, typeof WORK, string[]]>([
    ["no_balance", PROVIDER, ["switch", "retry"]],
    ["signed_out", WORK, ["sign_in", "switch"]],
    ["key_refused", PROVIDER, ["change_key", "switch"]],
    ["service_down", PROVIDER, ["retry", "switch"]],
    ["removed", WORK, ["switch"]],
    ["turned_off", WORK, ["turn_on", "switch"]],
    ["not_in_this_folder", WORK, ["switch", "folder"]],
    ["other", WORK, ["retry", "switch"]],
  ])("for %s", (reason, source, expected) => {
    expect(of(reason, source)).toEqual(expected)
  })

  it("wait for the reset, or try again when that isn't known or passed", () => {
    const offers = [HOME]
    expect(of("usage_limit", WORK, { until: LATER, offers })).toEqual([
      "switch",
      "wait",
    ])
    expect(of("usage_limit", WORK, { offers })).toEqual(["switch", "retry"])
    const passed = "2026-12-26T11:59:00Z"
    expect(of("usage_limit", WORK, { until: passed, offers })).toEqual([
      "switch",
      "retry",
    ])
  })

  it("name the best to go on with", () => {
    expect(
      stopButtons({ offers: [GLM, HOME] }, "no_balance", WORK, NOW)[0]
    ).toEqual({ type: "switch", offer: GLM })
  })

  it("leave out what there is nothing for", () => {
    expect(of("usage_limit", WORK, { until: LATER })).toEqual(["wait"])
    expect(of("removed", WORK, {})).toEqual([])
  })

  it("only offer what can be done to such a one", () => {
    // It has no account to sign in to.
    expect(of("signed_out", PROVIDER)).toEqual(["retry", "switch"])
    // Its key is in the agent's own settings.
    const own = testSource("codex", "", { by_key: true })
    expect(of("key_refused", own)).toEqual(["retry", "switch"])
  })
})

describe("the others that were ticked", () => {
  const ref = (id: number) => ({ conversation_id: id, attempt_id: `a${id}` })
  const ticked: TickedOthers = {
    to: "codex@home",
    refs: [ref(6), ref(7)],
    paid: false,
  }

  const hold = (offer: StopOffer, others: StopRef[], paid = false) =>
    tickHolds(ticked, { ...offer, others }, paid)

  it("stay ticked for their offer, whoever stops meanwhile", () => {
    expect(hold(HOME, [ref(6), ref(7), ref(8)])).toBe(true)
  })

  it("go along with another offer only when that takes the same", () => {
    expect(hold(GLM, [ref(7), ref(6)])).toBe(true)
    expect(hold(GLM, [ref(6)])).toBe(false)
    expect(hold(GLM, [ref(6), { ...ref(7), attempt_id: "b7" }])).toBe(false)
    expect(tickHolds(ticked, GLM, false)).toBe(false)
  })

  it("never go along with another offer that costs by use", () => {
    const offer = { ...GLM, others: ticked.refs }
    expect(tickHolds({ ...ticked, paid: true }, offer, true)).toBe(false)
  })

  it("don't once it costs something else", () => {
    expect(hold(HOME, ticked.refs, true)).toBe(false)
  })
})

it("a key of ours is one entered in Codeg", () => {
  expect(keyIsOurs(PROVIDER)).toBe(true)
  expect(keyIsOurs(VENDOR_KEY)).toBe(true)
  expect(keyIsOurs(WORK)).toBe(false)
  expect(keyIsOurs(null)).toBe(false)
})

it("a reset counts while it is ahead", () => {
  expect(resetsAt({ until: LATER }, NOW)).toBe(LATER)
  expect(resetsAt({ until: LATER }, Date.parse(LATER))).toBeNull()
  expect(resetsAt({}, NOW)).toBeNull()
})

describe("what ran out, in words", () => {
  const limit = (
    window_id?: string,
    scope: NonNullable<Failure["limit"]>["scope"] = { type: "account" }
  ) => limitWords({ limit: { window_id, scope } } as unknown as Failure)

  it("goes by the period, in the agents' own ids too", () => {
    expect(limit("five_hour")).toBe("five_hour")
    expect(limit("weekly")).toBe("weekly")
    expect(limit("seven_day")).toBe("weekly")
    expect(limit("weekly_model:opus")).toBe("weekly")
    expect(limit("monthly")).toBe("monthly")
    expect(limit("something")).toBe("any")
    expect(limit()).toBe("any")
    expect(limitWords(undefined)).toBe("any")
  })

  it("names the model when only that one is used up", () => {
    expect(limit("weekly", { type: "model", model_id: "opus" })).toBe("model")
  })
})

it("tells what is left in the units that matter", () => {
  const left = (minutes: number) =>
    timeLeft(new Date(NOW + minutes * 60_000).toISOString(), NOW)
  expect(left(150)).toEqual({ days: 0, hours: 2, minutes: 30 })
  expect(left(2 * 24 * 60 + 185)).toEqual({ days: 2, hours: 3, minutes: 0 })
  expect(left(0.2)).toEqual({ days: 0, hours: 0, minutes: 1 })
})
