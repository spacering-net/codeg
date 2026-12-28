import { createTranslator } from "next-intl"
import { describe, expect, it } from "vitest"

import messages from "@/i18n/messages/en.json"
import {
  DEFAULT_SOURCE_POLICY,
  type KindSources,
  type ReadinessSnapshot,
  type SourceSummary,
} from "@/lib/agent-contract"
import type {
  UsageBalance,
  UsageLimitsSnapshot,
  UsageState,
  UsageWindow,
} from "@/lib/types"

import {
  findSource,
  hasSignIn,
  keyIsOurs,
  nativeProviderLabel,
  outCause,
  shutOutBy,
  sourceLabel,
  sourceLabelOf,
  sourceStatus,
  sourceStatusText,
  type SourceLabelT,
  type SourceStatusT,
} from "./source-label"

const t = createTranslator({
  locale: "en",
  messages,
  namespace: "Sources.label",
}) as unknown as SourceLabelT
const ts = createTranslator({
  locale: "en",
  messages,
  namespace: "Sources.status",
}) as unknown as SourceStatusT

const NOW = Date.parse("2026-12-26T10:00:00Z")
const LATER = "2026-12-26T14:30:00.000Z"

function source(more: Partial<SourceSummary> = {}): SourceSummary {
  return {
    id: "claude_code@work",
    source_type: "login",
    enabled: true,
    ...more,
  }
}

function claude(more: Partial<KindSources> = {}): KindSources {
  return {
    kind: "claude_code",
    policy: DEFAULT_SOURCE_POLICY,
    sources: [],
    next: { type: "no_source", why: { type: "not_set_up" } },
    add: {},
    ...more,
  }
}

describe("sourceLabel", () => {
  it("is the user's name, else the account, the provider, the host", () => {
    const all = source({
      name: "Work",
      account: "me@example.com",
      provider: { id: 1, name: "Zhipu" },
      host: "open.bigmodel.cn",
      key_hint: "a1b2",
    })
    const label = (more: Partial<SourceSummary>) =>
      sourceLabel({ ...all, ...more }, "Claude Code", t)
    expect(label({})).toBe("Work")
    expect(label({ name: "" })).toBe("me@example.com")
    const nameless = { name: "", account: undefined }
    expect(label(nameless)).toBe("Zhipu")
    expect(label({ ...nameless, provider: undefined })).toBe("open.bigmodel.cn")
    expect(label({ ...nameless, provider: undefined, host: undefined })).toBe(
      "API key …a1b2"
    )
  })

  it("calls one Pi keeps itself by its brand, not its id", () => {
    const builtIn = (id: string, native_provider: string) =>
      sourceLabel({ id, source_type: "built_in", native_provider }, "", t)
    expect(builtIn("pi@zai", "zai")).toBe("Z.AI Coding Plan (Global)")
    expect(builtIn("pi@mine", "mine")).toBe("mine")
    // Another agent's says its own name for it.
    expect(builtIn("open_code@zai", "zai")).toBe("zai")
    expect(nativeProviderLabel("pi", "groq")).toBe("Groq")
  })

  it("says what kind it is where nothing names it", () => {
    expect(
      sourceLabel({ id: "claude_code", source_type: "own" }, "Claude Code", t)
    ).toBe("Same as terminal")
    expect(sourceLabel(source(), "Claude Code", t)).toBe("Claude Code account")
    expect(sourceLabel(source({ by_key: true }), "Claude Code", t)).toBe(
      "API key"
    )
    // A removed one whose provider is gone too.
    expect(
      sourceLabel(
        { id: "claude_code@zhipu", source_type: "provider" },
        "Claude Code",
        t
      )
    ).toBe("zhipu")
  })
})

describe("sourceLabelOf", () => {
  it("finds a removed one, and shows the slug of an unknown one", () => {
    const kinds = [
      claude({
        sources: [source({ name: "Work" })],
        removed: [source({ id: "claude_code@old", name: "Old" })],
      }),
    ]
    expect(sourceLabelOf(kinds, "claude_code@work", t)).toBe("Work")
    expect(sourceLabelOf(kinds, "claude_code@old", t)).toBe("Old")
    expect(sourceLabelOf(kinds, "claude_code@gone", t)).toBe("gone")
    expect(sourceLabelOf(kinds, "codex@x", t)).toBe("x")
    // Its own settings, before they are read.
    expect(sourceLabelOf(null, "claude_code", t)).toBe("Claude Code")
  })

  it("calls the kind's own settings by the source that stands for them", () => {
    const kinds = [
      claude({
        sources: [source({ name: "Work" })],
        own_as: "claude_code@work",
      }),
    ]
    expect(findSource(kinds, "claude_code")?.id).toBe("claude_code@work")
    expect(sourceLabelOf(kinds, "claude_code", t)).toBe("Work")
  })
})

function readiness(more: Partial<ReadinessSnapshot> = {}): ReadinessSnapshot {
  return {
    instance: "claude_code@work",
    launch: { type: "ready" },
    auth: "signed_in",
    install: { type: "idle" },
    ...more,
  }
}

function limit(more: Partial<UsageWindow> = {}): UsageWindow {
  return {
    id: "five_hour",
    kind: "session",
    label: "5 hours",
    scope_label: null,
    used_percent: 100,
    resets_at: LATER,
    duration_mins: 300,
    model_scope: [],
    ...more,
  }
}

function usage(
  windows: UsageWindow[],
  balances: UsageBalance[] = [],
  sources = ["claude_code@work"]
): UsageLimitsSnapshot {
  const state: UsageState = {
    kind: "available",
    windows,
    balances,
    reset_credits: null,
  }
  return {
    generation: "g",
    revision: 1,
    settings: {
      enabled: true,
      interval_mins: 10,
      disabled_agents: [],
      status_bar: true,
    },
    reports: [
      {
        id: "claude:1",
        source: "claude",
        provider_name: null,
        account_label: null,
        plan_label: null,
        agents: ["claude_code"],
        sources,
        state,
        checked_at: null,
        succeeded_at: null,
        live_at: null,
        refresh: "auto",
        retry_at: null,
        next_read_at: null,
        fetching: false,
        rejections: [],
      },
    ],
    agents: [],
  }
}

function balance(remaining: number): UsageBalance {
  return {
    id: "main",
    label: "Balance",
    unit: { kind: "currency", code: "CNY" },
    used: null,
    remaining,
    limit: null,
    topped_up: null,
    granted: null,
  }
}

describe("sourceStatus", () => {
  const of = (
    one: SourceSummary,
    snapshot: ReadinessSnapshot | null,
    limits: UsageLimitsSnapshot | null = null
  ) => sourceStatus(one, snapshot, limits, NOW)

  it("is off before anything else", () => {
    expect(
      of(source({ enabled: undefined }), readiness({ auth: "signed_out" }))
    ).toEqual({ type: "off" })
  })

  it("tells a missing sign-in from a refused or missing key", () => {
    const out = readiness({
      launch: { type: "blocked", reason: "needs_sign_in" },
      auth: "signed_out",
      fix: "sign_in",
    })
    expect(of(source(), out)).toEqual({ type: "signed_out" })
    const provider = source({ source_type: "provider" })
    expect(of(provider, out)).toEqual({ type: "no_key" })
    expect(of({ ...provider, key_hint: "a1b2" }, out)).toEqual({
      type: "key_refused",
    })
    expect(of(source({ by_key: true }), out)).toEqual({ type: "key_refused" })
  })

  it("says what neither its readiness nor its usage does", () => {
    const provider = source({ source_type: "provider", key_hint: "a1b2" })
    for (const out of ["no_balance", "service_down"] as const) {
      expect(of({ ...provider, out }, readiness())).toEqual({ type: out })
      // What keeps it from being let in comes first, and so does its switch.
      expect(
        of({ ...provider, out }, readiness({ auth: "signed_out" }))
      ).toEqual({ type: "key_refused" })
      expect(of({ ...provider, out, enabled: undefined }, null)).toEqual({
        type: "off",
      })
    }
  })

  it("can't use a provider without an address, whatever else is known", () => {
    const provider = source({ source_type: "provider", no_address: true })
    expect(of(provider, readiness())).toEqual({ type: "no_address" })
    expect(of(provider, null)).toEqual({ type: "no_address" })
    expect(of({ ...provider, enabled: undefined }, readiness())).toEqual({
      type: "off",
    })
  })

  it("never takes an unknown sign-in for a missing one", () => {
    const unsure = readiness({ auth: "unknown" })
    expect(of(source(), unsure)).toEqual({ type: "unknown" })
    // A key has no sign-in to ask about.
    expect(of(source({ by_key: true }), unsure)).toEqual({ type: "ready" })
    expect(of(source({ source_type: "provider" }), unsure)).toEqual({
      type: "ready",
    })
  })

  it("leaves what is wrong with the agent itself to the agent", () => {
    expect(
      of(
        source(),
        readiness({ launch: { type: "blocked", reason: "too_old" } })
      )
    ).toEqual({ type: "ready" })
  })

  it("asks for a repair, and waits for the first check", () => {
    expect(
      of(
        source(),
        readiness({
          launch: { type: "blocked", reason: "broken" },
          fix: "repair_shared_folder",
        })
      )
    ).toEqual({ type: "needs_repair" })
    expect(of(source(), null)).toEqual({ type: "checking" })
  })

  it("is used up until its last spent window resets", () => {
    const weekly = "2026-12-29T00:00:00.000Z"
    const both = usage([limit(), limit({ id: "weekly", resets_at: weekly })])
    expect(of(source(), readiness(), both)).toEqual({
      type: "used_up",
      until: weekly,
    })
    // Another source's report says nothing about this one.
    expect(
      of(source(), readiness(), usage([limit()], [], ["claude_code"]))
    ).toEqual({ type: "ready" })
  })

  it("isn't used up by a window that meters a part, or an old reading", () => {
    const parts = usage([
      limit({ id: "weekly_model:opus", model_scope: ["opus"] }),
      limit({ id: "monthly_spend", kind: "monthly" }),
      limit({ resets_at: "2026-12-26T09:00:00Z" }),
    ])
    expect(of(source(), readiness(), parts)).toEqual({ type: "ready" })
  })

  it("counts an empty balance only for one paid by use alone", () => {
    const provider = source({ source_type: "provider" })
    expect(of(provider, readiness(), usage([], [balance(0)]))).toEqual({
      type: "used_up",
    })
    expect(of(provider, readiness(), usage([], [balance(3)]))).toEqual({
      type: "ready",
    })
    const plan = usage([limit({ used_percent: 20 })], [balance(0)])
    expect(of(source(), readiness(), plan)).toEqual({ type: "ready" })
  })
})

describe("how a source gets in", () => {
  const LOGIN = source()
  const VENDOR_KEY = source({ by_key: true, key_hint: "a1b2" })
  const OWN_KEY = source({ source_type: "own", by_key: true })
  const PROVIDER = source({ source_type: "provider", key_hint: "a1b2" })
  const BUILT_IN = source({ source_type: "built_in" })

  it("is a sign-in only where there is an account", () => {
    expect(hasSignIn(LOGIN)).toBe(true)
    expect(hasSignIn(source({ source_type: "own" }))).toBe(true)
    for (const other of [VENDOR_KEY, OWN_KEY, PROVIDER, BUILT_IN]) {
      expect(hasSignIn(other)).toBe(false)
    }
  })

  it("is a key of ours where that is entered in Codeg", () => {
    expect(keyIsOurs(PROVIDER)).toBe(true)
    expect(keyIsOurs(VENDOR_KEY)).toBe(true)
    for (const other of [LOGIN, OWN_KEY, BUILT_IN]) {
      expect(keyIsOurs(other)).toBe(false)
    }
  })

  it("says what is wrong with that", () => {
    expect(shutOutBy(LOGIN)).toBe("signed_out")
    expect(shutOutBy(VENDOR_KEY)).toBe("key_refused")
    expect(shutOutBy(OWN_KEY)).toBe("key_refused")
    expect(shutOutBy(PROVIDER)).toBe("key_refused")
    const provider = { id: 7, name: "Zhipu GLM" }
    const unhinted = source({ source_type: "provider", provider })
    expect(shutOutBy(unhinted)).toBe("no_key")
    // Too short to show the end of, it is there all the same.
    const short = { ...unhinted, provider: { ...provider, has_key: true } }
    expect(shutOutBy(short)).toBe("key_refused")
  })

  it("puts an agent's reason right, and leaves the others", () => {
    expect(outCause("signed_out", PROVIDER)).toBe("key_refused")
    expect(outCause("signed_out", LOGIN)).toBe("signed_out")
    expect(outCause("signed_out", null)).toBe("signed_out")
    expect(outCause("key_refused", { ...PROVIDER, key_hint: undefined })).toBe(
      "no_key"
    )
    // A login's agent may use a key all the same.
    expect(outCause("key_refused", LOGIN)).toBe("key_refused")
    expect(outCause("usage_limit", PROVIDER)).toBe("usage_limit")
  })
})

describe("sourceStatusText", () => {
  it("says when a used-up one is back, where that is known", () => {
    expect(sourceStatusText({ type: "ready" }, ts, "en")).toBe("Ready")
    expect(sourceStatusText({ type: "used_up" }, ts, "en")).toBe("Used up")
    expect(
      sourceStatusText({ type: "used_up", until: LATER }, ts, "en", NOW)
    ).toMatch(/^Used up, resets .*30/)
  })
})
