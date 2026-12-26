import { describe, expect, it } from "vitest"

import {
  needsSignIn,
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import type {
  BlockReason,
  KindSources,
  NoSource,
  ReadinessSnapshot,
  SourceSummary,
} from "@/lib/agent-contract"
import type { AcpAgentInfo } from "@/lib/types"

import { claude, fiveHours, source, usage } from "../sources/test-fixtures"
import {
  agentRowState,
  groupRows,
  installedVersion,
  newerVersion,
  rowAction,
  rowConnection,
  rowTone,
  sortAgents,
  withOrder,
  type AgentRowState,
} from "./agent-row"
import { agentInfo } from "./test-fixtures"

const CLAUDE = "claude_code"
const WORK = source("claude_code@work", { name: "Work" })
const HOME = source("claude_code@home", { name: "Home" })

const blocked = (reason: BlockReason): ReadinessSnapshot => ({
  ...ready(CLAUDE),
  launch: { type: "blocked", reason },
})
const without = (why: NoSource): KindSources =>
  claude([WORK], { next: { type: "no_source", why } })

const stateOf = (more: Partial<Parameters<typeof agentRowState>[0]> = {}) =>
  agentRowState({
    enabled: true,
    readiness: ready(CLAUDE),
    loaded: true,
    sources: claude([WORK]),
    usage: null,
    ...more,
  })

describe("agentRowState", () => {
  it("is ready with something to run on, and one that can't be told isn't a problem", () => {
    expect(stateOf()).toEqual({ type: "ready" })
    expect(
      stateOf({ sources: claude([WORK], { next: { type: "unknown" } }) })
    ).toEqual({ type: "ready" })
    // An agent whose connections weren't read yet says what readiness knows.
    expect(stateOf({ sources: null })).toEqual({ type: "ready" })
  })

  it("names what keeps the program from starting before its connections", () => {
    const signedOut = without({ type: "sign_in_needed" })
    expect(
      stateOf({ readiness: notInstalled(CLAUDE), sources: signedOut })
    ).toEqual({ type: "not_installed" })
    expect(
      stateOf({ readiness: blocked("too_old"), sources: signedOut })
    ).toEqual({ type: "too_old" })
    expect(
      stateOf({ readiness: blocked("needs_runtime"), sources: signedOut })
    ).toEqual({ type: "broken", why: "needs_runtime" })
    for (const reason of ["broken", "unknown"] as const) {
      expect(
        stateOf({ readiness: blocked(reason), sources: signedOut })
      ).toEqual({ type: "broken", why: "broken" })
    }
  })

  it("puts being off before its connections, and behind not being there", () => {
    expect(
      stateOf({ enabled: false, sources: without({ type: "not_set_up" }) })
    ).toEqual({ type: "off" })
    expect(
      stateOf({ enabled: false, readiness: notInstalled(CLAUDE) })
    ).toEqual({ type: "not_installed" })
  })

  it("says what is missing to run on", () => {
    for (const type of ["not_set_up", "all_off", "sign_in_needed"] as const) {
      expect(stateOf({ sources: without({ type }) })).toEqual({ type })
    }
    expect(stateOf({ sources: without({ type: "all_out" }) })).toEqual({
      type: "used_up",
    })
    expect(
      stateOf({
        sources: without({
          type: "all_out",
          earliest: "2026-12-26T18:00:00Z",
        }),
      })
    ).toEqual({ type: "used_up", until: "2026-12-26T18:00:00Z" })
    expect(
      stateOf({
        sources: claude([WORK, HOME], {
          next: { type: "ask_user", candidates: [WORK.id, HOME.id] },
        }),
      })
    ).toEqual({ type: "none_automatic" })
  })

  // With nothing left anywhere the backend still picks one: the first back.
  it("is used up when the one that is picked is, until that is back", () => {
    const at = "2026-12-26T18:00:00.000Z"
    const now = Date.parse("2026-12-26T16:00:00Z")
    const left = (used: number, resets: string | null = null) =>
      stateOf({ usage: usage({ [WORK.id]: [fiveHours(used, resets)] }), now })
    expect(left(100, at)).toEqual({ type: "used_up", until: at })
    expect(left(100)).toEqual({ type: "used_up" })
    expect(left(99, at)).toEqual({ type: "ready" })
    // It was back before the next reading.
    expect(left(100, "2026-12-26T15:00:00.000Z")).toEqual({ type: "ready" })
  })

  it("says that nothing it could run on has an address for it", () => {
    const lost = (id: string) =>
      source(id, { source_type: "provider", no_address: true })
    const zhipu = lost("claude_code@zhipu")
    const kimi = lost("claude_code@kimi")
    expect(stateOf({ sources: claude([zhipu]) })).toEqual({
      type: "no_address",
    })
    const asked = (...sources: SourceSummary[]) =>
      stateOf({
        sources: claude(sources, {
          next: { type: "ask_user", candidates: sources.map(({ id }) => id) },
        }),
      })
    expect(asked(zhipu, kimi)).toEqual({ type: "no_address" })
    expect(asked(zhipu, WORK)).toEqual({ type: "none_automatic" })
  })

  it("goes by the connections where the agent's own settings are signed out", () => {
    const readiness = needsSignIn(CLAUDE)
    expect(stateOf({ readiness })).toEqual({ type: "ready" })
    expect(stateOf({ readiness, sources: null })).toEqual({
      type: "sign_in_needed",
    })
  })

  it("is being installed, whoever started that", () => {
    const install = { type: "installing", progress: 40 } as const
    expect(
      stateOf({ readiness: { ...notInstalled(CLAUDE), install } })
    ).toEqual({ type: "installing", install })
    expect(stateOf({ enabled: false, changing: "install_npx" })).toEqual({
      type: "installing",
      install: { type: "installing" },
    })
    expect(stateOf({ changing: "uninstall_npx" })).toEqual({ type: "removing" })
  })

  it("tells of a failed install unless what was there still starts", () => {
    const install = { type: "failed", log: "no space" } as const
    expect(
      stateOf({ readiness: { ...notInstalled(CLAUDE), install } })
    ).toEqual({ type: "broken", why: "install_failed" })
    expect(stateOf({ readiness: { ...ready(CLAUDE), install } })).toEqual({
      type: "ready",
    })
  })

  it("is being looked at until its snapshot came", () => {
    expect(stateOf({ readiness: null, loaded: false, sources: null })).toEqual({
      type: "checking",
    })
    expect(
      stateOf({
        readiness: { ...ready(CLAUDE), launch: { type: "checking" } },
        sources: null,
      })
    ).toEqual({ type: "checking" })
    expect(stateOf({ readiness: null, sources: null })).toEqual({
      type: "ready",
    })
  })
})

describe("the row's one button", () => {
  const plain = { updatable: false, guided: false }
  const cases: [AgentRowState, ReturnType<typeof rowAction>][] = [
    [{ type: "installing", install: { type: "installing" } }, null],
    [
      {
        type: "installing",
        install: { type: "installing", cancellable: true },
      },
      "cancel_install",
    ],
    [{ type: "removing" }, null],
    [{ type: "not_installed" }, "install"],
    [{ type: "too_old" }, "update"],
    [{ type: "broken", why: "install_failed" }, "retry"],
    [{ type: "broken", why: "broken" }, "retry"],
    [{ type: "broken", why: "needs_runtime" }, "install"],
    [{ type: "off" }, null],
    [{ type: "not_set_up" }, "connect"],
    [{ type: "all_off" }, null],
    [{ type: "sign_in_needed" }, "sign_in"],
    [{ type: "used_up" }, null],
    [{ type: "none_automatic" }, null],
    [{ type: "no_address" }, null],
    [{ type: "ready" }, null],
    [{ type: "checking" }, null],
  ]
  it.each(cases)("for %o is %s", (state, action) => {
    expect(rowAction(state, plain)).toBe(action)
  })

  it("offers a newer version once nothing else is wrong", () => {
    const updatable = { ...plain, updatable: true }
    for (const type of [
      "ready",
      "used_up",
      "none_automatic",
      "no_address",
      "all_off",
    ] as const) {
      expect(rowAction({ type }, updatable)).toBe("update")
    }
    expect(rowAction({ type: "off" }, updatable)).toBeNull()
    expect(rowAction({ type: "sign_in_needed" }, updatable)).toBe("sign_in")
  })

  it("explains the install of an agent Codeg doesn't install", () => {
    expect(
      rowAction({ type: "not_installed" }, { ...plain, guided: true })
    ).toBe("install_guide")
  })

  it("colours a problem of the program apart from one of its connections", () => {
    expect(rowTone({ type: "ready" })).toBe("good")
    expect(rowTone({ type: "sign_in_needed" })).toBe("warn")
    expect(rowTone({ type: "broken", why: "broken" })).toBe("bad")
    expect(rowTone({ type: "off" })).toBe("muted")
    expect(rowTone({ type: "checking" })).toBe("busy")
  })
})

describe("versions", () => {
  const old = (more: Partial<AcpAgentInfo> = {}) =>
    agentInfo({ installed_version: "0.9.0", ...more })

  it("offers the recommended version over an older one", () => {
    expect(newerVersion(old(), null)).toBe("1.0.0")
    expect(newerVersion(old({ installed_version: "1.0.0" }), null)).toBeNull()
    expect(newerVersion(old({ installed_version: null }), null)).toBeNull()
    // Its version is what the user typed, and its own installer's to raise.
    expect(newerVersion(old({ custom_source: "manual" }), null)).toBeNull()
    expect(newerVersion(old({ distribution_type: "system" }), null)).toBeNull()
  })

  it("leaves the CLIs Codeg keeps up to date to readiness", () => {
    const native = old({ agent_type: CLAUDE, distribution_type: "native" })
    expect(newerVersion(native, ready(CLAUDE))).toBeNull()
    expect(
      newerVersion(native, {
        ...ready(CLAUDE),
        advisories: [{ type: "update_available", version: "2.0.0" }],
      })
    ).toBe("2.0.0")
  })

  it("shows the version of the copy that is started", () => {
    const agent = old()
    expect(installedVersion(agent, null)).toBe("0.9.0")
    expect(
      installedVersion(agent, { ...ready(CLAUDE), version: "1.2.0" })
    ).toBe("1.2.0")
    expect(
      installedVersion(agent, {
        ...ready(CLAUDE),
        source: { origin: "mine", path: "/opt/claude" },
        version: "1.3.0",
      })
    ).toBe("1.3.0")
  })
})

describe("rowConnection", () => {
  const label = ({ name, id }: { name?: string; id: string }) => name ?? id

  it("shows the one new conversations run on, with its tightest limit", () => {
    const sources = claude([WORK, HOME], {
      next: { type: "picked", instance: HOME.id, reason: { type: "only" } },
    })
    expect(
      rowConnection(
        sources,
        usage({
          [HOME.id]: [fiveHours(30), { ...fiveHours(75), id: "weekly" }],
        }),
        label
      )
    ).toEqual({ name: "Home", left: 25, metered: false, others: 1 })
  })

  it("falls back to the first one that is on, then to the first", () => {
    const off = { ...WORK, enabled: false }
    const next = { type: "no_source", why: { type: "all_out" } } as const
    expect(
      rowConnection(claude([off, HOME], { next }), null, label)?.name
    ).toBe("Home")
    expect(
      rowConnection(
        claude([off], {
          next: { type: "no_source", why: { type: "all_off" } },
        }),
        null,
        label
      )
    ).toEqual({ name: "Work", left: null, metered: false, others: 0 })
  })

  it("has nothing to show without connections, or while they aren't read", () => {
    expect(rowConnection(null, null, label)).toBeNull()
    expect(rowConnection(claude([]), null, label)).toBeNull()
    // Own settings with nothing in them are no connection to name.
    expect(
      rowConnection(
        claude([source(CLAUDE)], {
          next: { type: "no_source", why: { type: "not_set_up" } },
        }),
        null,
        label
      )
    ).toBeNull()
  })
})

describe("the order", () => {
  const row = (enabled: boolean, type: "ready" | "not_installed" | "off") => ({
    enabled,
    state: { type },
  })

  it("folds away what is off or not there", () => {
    const rows = [
      row(true, "ready"),
      row(false, "off"),
      row(true, "not_installed"),
    ]
    expect(groupRows(rows)).toEqual({
      used: [rows[0]],
      unused: [rows[1], rows[2]],
    })
  })

  it("sorts by its number, then by name", () => {
    const agents = [
      agentInfo({ agent_type: "pi", name: "Pi", sort_order: 1 }),
      agentInfo({ agent_type: "gemini", name: "Gemini", sort_order: 1 }),
      agentInfo({ agent_type: "codex", name: "Codex", sort_order: 0 }),
    ]
    expect(sortAgents(agents).map((agent) => agent.name)).toEqual([
      "Codex",
      "Gemini",
      "Pi",
    ])
  })

  it("puts the sorted ones first and numbers all of them again", () => {
    const agents = (["codex", "gemini", "pi", "grok"] as const).map(
      (agent_type, sort_order) => agentInfo({ agent_type, sort_order })
    )
    const moved = withOrder(agents, ["pi", "codex"])
    expect(moved.map((agent) => agent.agent_type)).toEqual([
      "pi",
      "codex",
      "gemini",
      "grok",
    ])
    expect(moved.map((agent) => agent.sort_order)).toEqual([0, 1, 2, 3])
  })
})
