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
  agentState,
  canUpgrade,
  connectionAction,
  groupRows,
  hasNewer,
  isUpgrading,
  installedVersion,
  isFirstInstall,
  newerVersion,
  programAction,
  rowConnection,
  sortAgents,
  withOrder,
  type AgentRowAction,
  type AgentState,
  type ConnectionProblem,
  type ProgramState,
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

const stateOf = (more: Partial<Parameters<typeof agentState>[0]> = {}) =>
  agentState({
    enabled: true,
    readiness: ready(CLAUDE),
    loaded: true,
    sources: claude([WORK]),
    usage: null,
    ...more,
  })

const WELL: AgentState = { program: null, settled: null, problem: null }
const program = (
  state: ProgramState,
  settled: ProgramState | null = state
): AgentState => ({
  program: state,
  settled,
  problem: null,
})
const problem = (state: ConnectionProblem): AgentState => ({
  program: null,
  settled: null,
  problem: state,
})

describe("agentState", () => {
  it("is well with something to run on, and one that can't be told isn't a problem", () => {
    expect(stateOf()).toEqual(WELL)
    expect(
      stateOf({ sources: claude([WORK], { next: { type: "unknown" } }) })
    ).toEqual(WELL)
    // An agent whose connections weren't read yet says what readiness knows.
    expect(stateOf({ sources: null })).toEqual(WELL)
  })

  it("names what keeps the program from starting apart from its connections", () => {
    const signedOut = without({ type: "sign_in_needed" })
    const signIn = { type: "sign_in_needed" }
    expect(
      stateOf({ readiness: blocked("too_old"), sources: signedOut })
    ).toEqual({ ...program({ type: "too_old" }), problem: signIn })
    expect(
      stateOf({
        readiness: { ...blocked("needs_runtime"), missing_runtime: "uv" },
        sources: signedOut,
      })
    ).toEqual({
      ...program({ type: "broken", why: "needs_runtime", runtime: "uv" }),
      problem: signIn,
    })
    for (const reason of ["broken", "unknown"] as const) {
      expect(stateOf({ readiness: blocked(reason) })).toEqual(
        program({ type: "broken", why: "broken" })
      )
    }
  })

  it("says nothing of the connections of one that is off or not there", () => {
    const sources = without({ type: "not_set_up" })
    expect(stateOf({ enabled: false, sources })).toEqual(WELL)
    expect(stateOf({ readiness: notInstalled(CLAUDE), sources })).toEqual(
      program({ type: "not_installed" })
    )
  })

  it("says what is missing to run on", () => {
    for (const type of ["not_set_up", "all_off", "sign_in_needed"] as const) {
      expect(stateOf({ sources: without({ type }) })).toEqual(problem({ type }))
    }
    expect(stateOf({ sources: without({ type: "all_out" }) })).toEqual(
      problem({ type: "used_up" })
    )
    expect(
      stateOf({
        sources: without({
          type: "all_out",
          earliest: "2026-12-26T18:00:00Z",
        }),
      })
    ).toEqual(problem({ type: "used_up", until: "2026-12-26T18:00:00Z" }))
    expect(
      stateOf({
        sources: claude([WORK, HOME], {
          next: { type: "ask_user", candidates: [WORK.id, HOME.id] },
        }),
      })
    ).toEqual(problem({ type: "none_automatic" }))
  })

  // With nothing left anywhere the backend still picks one: the first back.
  it("is used up when the one that is picked is, until that is back", () => {
    const at = "2026-12-26T18:00:00.000Z"
    const now = Date.parse("2026-12-26T16:00:00Z")
    const left = (used: number, resets: string | null = null) =>
      stateOf({ usage: usage({ [WORK.id]: [fiveHours(used, resets)] }), now })
    expect(left(100, at)).toEqual(problem({ type: "used_up", until: at }))
    expect(left(100)).toEqual(problem({ type: "used_up" }))
    expect(left(99, at)).toEqual(WELL)
    // It was back before the next reading.
    expect(left(100, "2026-12-26T15:00:00.000Z")).toEqual(WELL)
  })

  it("says that nothing it could run on has an address for it", () => {
    const lost = (id: string) =>
      source(id, { source_type: "provider", no_address: true })
    const zhipu = lost("claude_code@zhipu")
    const kimi = lost("claude_code@kimi")
    expect(stateOf({ sources: claude([zhipu]) })).toEqual(
      problem({ type: "no_address" })
    )
    const asked = (...sources: SourceSummary[]) =>
      stateOf({
        sources: claude(sources, {
          next: { type: "ask_user", candidates: sources.map(({ id }) => id) },
        }),
      })
    expect(asked(zhipu, kimi)).toEqual(problem({ type: "no_address" }))
    expect(asked(zhipu, WORK)).toEqual(problem({ type: "none_automatic" }))
  })

  it("says it of the key where there is no sign-in", () => {
    const shutOut = (...sources: SourceSummary[]) =>
      stateOf({
        sources: claude(sources, {
          next: { type: "no_source", why: { type: "sign_in_needed" } },
        }),
      })
    const zhipu = source("claude_code@zhipu", { source_type: "provider" })
    const ownKey = source(CLAUDE, { source_type: "own", by_key: true })
    expect(shutOut(zhipu)).toEqual(problem({ type: "no_key", isOurs: true }))
    expect(shutOut({ ...zhipu, key_hint: "a1b2" })).toEqual(
      problem({ type: "key_refused", isOurs: true })
    )
    expect(shutOut(ownKey)).toEqual(
      problem({ type: "key_refused", isOurs: false })
    )
    // The first that can be put right from here is the one it is about.
    expect(shutOut(ownKey, WORK, zhipu)).toEqual(
      problem({ type: "sign_in_needed" })
    )
  })

  it("goes by the connections where the agent's own settings are signed out", () => {
    const readiness = needsSignIn(CLAUDE)
    expect(stateOf({ readiness })).toEqual(WELL)
    expect(stateOf({ readiness, sources: null })).toEqual(
      problem({ type: "sign_in_needed" })
    )
  })

  it("is being installed, whoever started that", () => {
    const install = { type: "installing", progress: 40 } as const
    expect(
      stateOf({ readiness: { ...notInstalled(CLAUDE), install } })
    ).toEqual(
      program({ type: "installing", install }, { type: "not_installed" })
    )
    expect(stateOf({ enabled: false, changing: "install_npx" })).toEqual(
      program({ type: "installing", install: { type: "installing" } }, null)
    )
    expect(stateOf({ changing: "uninstall_npx" })).toEqual(
      program({ type: "removing" }, null)
    )
  })

  it("tells of a failed install unless what was there still starts", () => {
    const install = { type: "failed", log: "no space" } as const
    expect(
      stateOf({ readiness: { ...notInstalled(CLAUDE), install } })
    ).toEqual(program({ type: "broken", why: "install_failed" }))
    expect(stateOf({ readiness: { ...ready(CLAUDE), install } })).toEqual(WELL)
  })

  it("is being looked at until its snapshot came", () => {
    const checking = program({ type: "checking" })
    expect(stateOf({ readiness: null, loaded: false, sources: null })).toEqual(
      checking
    )
    expect(
      stateOf({
        readiness: { ...ready(CLAUDE), launch: { type: "checking" } },
        sources: null,
      })
    ).toEqual(checking)
    expect(stateOf({ readiness: null, sources: null })).toEqual(WELL)
  })
})

describe("the one thing to do", () => {
  const actionFor = (
    state: ProgramState | null,
    {
      newer = null,
      ...agent
    }: Partial<AcpAgentInfo> & { newer?: string | null } = {}
  ) => programAction({ agent: agentInfo(agent), program: state, newer })

  const cases: [ProgramState | null, AgentRowAction | null][] = [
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
    [{ type: "broken", why: "needs_runtime", runtime: "uv" }, "install"],
    [{ type: "checking" }, null],
    [null, null],
  ]
  it.each(cases)("about the program for %o is %s", (state, action) => {
    expect(actionFor(state)).toBe(action)
  })

  it("is a newer version once nothing is wrong with the program", () => {
    expect(actionFor(null, { newer: "2.0.0" })).toBe("update")
    expect(actionFor({ type: "not_installed" }, { newer: "2.0.0" })).toBe(
      "install"
    )
  })

  it("explains the install of an agent Codeg doesn't install", () => {
    expect(
      actionFor({ type: "not_installed" }, { distribution_type: "system" })
    ).toBe("install_guide")
  })

  it("about the connections is to add one, to sign in or another key", () => {
    expect(connectionAction({ type: "not_set_up" })).toBe("connect")
    expect(connectionAction({ type: "sign_in_needed" })).toBe("sign_in")
    for (const type of ["key_refused", "no_key"] as const) {
      expect(connectionAction({ type, isOurs: true })).toBe("change_key")
      expect(connectionAction({ type, isOurs: false })).toBeNull()
    }
    for (const type of [
      "all_off",
      "used_up",
      "none_automatic",
      "no_address",
    ] as const) {
      expect(connectionAction({ type })).toBeNull()
    }
    expect(connectionAction(null)).toBeNull()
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

  it("offers none once either look at it found the upgrade", () => {
    const { agent_type: agentType } = old()
    const started = (version: string) => ({ ...ready(agentType), version })
    expect(newerVersion(old(), started("0.9.0"))).toBe("1.0.0")
    expect(newerVersion(old(), started("1.0.0"))).toBeNull()
    expect(
      newerVersion(old({ installed_version: "1.0.0" }), started("0.9.0"))
    ).toBeNull()
  })

  it("offers none where an older copy is started all the same", () => {
    const { agent_type: agentType } = old()
    const unused = { type: "unused_install", version: "0.9.5" } as const
    expect(
      newerVersion(old(), {
        ...ready(agentType),
        advisories: [{ ...unused, path: "/opt/bin/agent" }],
      })
    ).toBeNull()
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

describe("an upgrade that failed", () => {
  it("takes nothing away from what is there", () => {
    const failed = { type: "failed", log: "no network" } as const
    const after = (snapshot: ReadinessSnapshot) =>
      stateOf({ readiness: { ...snapshot, install: failed } }).program
    expect(after(ready(CLAUDE))).toBeNull()
    expect(after(blocked("needs_sign_in"))).toBeNull()
    expect(after(notInstalled(CLAUDE))).toEqual({
      type: "broken",
      why: "install_failed",
    })
  })
})

describe("canUpgrade", () => {
  const newer = (
    more: Partial<Parameters<typeof canUpgrade>[0]> = {},
    distribution_type = "npx"
  ) => ({
    agent: agentInfo({ distribution_type }),
    enabled: true,
    program: null,
    newer: "2.0.0",
    queued: false,
    ...more,
  })

  it("is for those in use that there is a newer version of", () => {
    expect(canUpgrade(newer())).toBe(true)
    expect(canUpgrade(newer({ program: { type: "too_old" } }))).toBe(true)
    expect(canUpgrade(newer({ newer: null }))).toBe(false)
    expect(canUpgrade(newer({ enabled: false }))).toBe(false)
  })

  it("isn't for one that is on its way already", () => {
    const installing = (upgrading?: boolean) =>
      newer({
        program: {
          type: "installing",
          install: { type: "installing", upgrading },
        },
      })
    for (const row of [newer({ queued: true }), installing(true)]) {
      expect(canUpgrade(row)).toBe(false)
      expect(isUpgrading(row)).toBe(true)
    }
    expect(isUpgrading(installing())).toBe(false)
    expect(canUpgrade(newer({ program: { type: "removing" } }))).toBe(false)
    expect(isUpgrading(newer())).toBe(false)
  })

  it("leaves the user's own copies to them", () => {
    const own = newer({}, "native")
    expect(hasNewer(own)).toBe(true)
    expect(canUpgrade(own)).toBe(false)
  })
})

describe("isFirstInstall", () => {
  const installing = {
    type: "installing",
    install: { type: "installing" },
  } as const
  const missing = { type: "not_installed" } as const

  it("is so while one that wasn't there is installed", () => {
    expect(
      isFirstInstall({ program: installing, settled: missing, version: null })
    ).toBe(true)
    // The version of one that was removed before.
    expect(
      isFirstInstall({
        program: installing,
        settled: missing,
        version: "1.0.0",
      })
    ).toBe(true)
    // It is being looked at.
    expect(
      isFirstInstall({
        program: installing,
        settled: { type: "checking" },
        version: null,
      })
    ).toBe(true)
  })

  it("isn't so through a later one, nor with nothing under way", () => {
    expect(
      isFirstInstall({ program: installing, settled: null, version: "1.0.0" })
    ).toBe(false)
    const failed = { type: "broken", why: "install_failed" } as const
    for (const state of [missing, failed, null]) {
      expect(
        isFirstInstall({ program: state, settled: state, version: null })
      ).toBe(false)
    }
  })
})

describe("the order", () => {
  it("folds away what is off or not there", () => {
    const rows = [
      { enabled: true, program: null },
      { enabled: false, program: null },
      { enabled: true, program: { type: "not_installed" as const } },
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
