import { readdirSync, readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"

import {
  formatAgentInstanceId,
  type InstanceSummary,
  itemRenderKind,
  parseAgentInstanceId,
  parseConfigOption,
  parseDispatchOutcome,
  parseEventEnvelope,
  parseFailure,
  parseItem,
  parseMoveError,
  parseMovePlan,
  parseReadinessSnapshot,
  parseRequest,
  parseSessionCapabilities,
  parseSessionPatch,
  parseSignInFlow,
  parseTranscriptPage,
  parseTranscriptSnapshot,
  parseTrustRecord,
} from "./index"

// The golden fixtures the Rust side round-trips
// (`codeg-protocol/tests/agent_contract_fixtures.rs`): the TS parsers must
// read every one unchanged, and read each `unknown…` case into its catch-all.
const FIXTURE_DIR = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract"
)

/** Every fixture as `[name without ".json", JSON]`, sorted by name. */
const fixtures = readdirSync(FIXTURE_DIR)
  .filter((file) => file.endsWith(".json"))
  .sort()
  .map((file): [string, unknown] => [
    file.slice(0, -".json".length),
    JSON.parse(readFileSync(resolve(FIXTURE_DIR, file), "utf8")),
  ])

/** `["event", "item_upsert"]` for `event.item_upsert`. */
function contractAndCase(name: string): [string, string] {
  const dot = name.indexOf(".")
  return [name.slice(0, dot), name.slice(dot + 1)]
}

function isUnknownCase(name: string): boolean {
  return contractAndCase(name)[1].startsWith("unknown")
}

function defined<T>(value: T | null): T {
  expect(value).not.toBeNull()
  return value as T
}

/** The parser of each contract the frontend receives. */
const PARSERS: Record<string, (value: unknown) => unknown> = {
  event: parseEventEnvelope,
  item: parseItem,
  request: parseRequest,
  failure: parseFailure,
  readiness: parseReadinessSnapshot,
  sign_in: parseSignInFlow,
  trust_record: parseTrustRecord,
  move_plan: parseMovePlan,
  move_error: parseMoveError,
  option: parseConfigOption,
  capabilities: parseSessionCapabilities,
  dispatch: parseDispatchOutcome,
  transcript_snapshot: parseTranscriptSnapshot,
  transcript_page: parseTranscriptPage,
}

/** Contracts the frontend only sends, or that have no open tags: types only. */
const TYPES_ONLY = new Set([
  "answer",
  "switch",
  "initial_option",
  "initial_option_result",
  "setter",
  "instance_summary",
  "onboarding",
  "move_facts",
  "move_outcome",
])

/** What each `unknown…` fixture must read as. */
const UNKNOWN_CASES: Record<string, (value: unknown) => void> = {
  "event.unknown": (value) => {
    expect(parseEventEnvelope(value)).toEqual({
      seq: 14,
      connection_id: "conn-1",
      type: "unknown",
    })
  },
  "item.unknown": (value) => {
    const item = defined(parseItem(value))
    expect(item).toEqual({
      id: "seg0:x:1",
      status: "completed",
      type: "unknown",
    })
    expect(itemRenderKind(item)).toBe("unmodelled")
  },
  "item.unknown_canonical": (value) => {
    const item = defined(parseItem(value))
    expect(item).toMatchObject({
      type: "tool_call",
      name: "Teleport",
      canonical: "other",
    })
    expect(itemRenderKind(item)).toBe("tool_call")
  },
  "request.unknown": (value) => {
    expect(parseRequest(value)).toEqual({
      request_id: "future:1",
      response_route: "live",
      type: "unknown",
    })
  },
  "request.unknown_subject": (value) => {
    expect(parseRequest(value)).toMatchObject({
      type: "approval",
      subject: "unknown",
    })
  },
  "failure.unknown": (value) => {
    expect(parseFailure(value)).toEqual({
      class: "other",
      message: "A class this build doesn't know",
    })
  },
  "readiness.unknown_reason": (value) => {
    expect(parseReadinessSnapshot(value)).toMatchObject({
      launch: { type: "blocked", reason: "unknown" },
      advisories: [{ type: "unknown" }],
      fix: "unknown",
    })
  },
  "move_plan.unknown": (value) => {
    expect(parseMovePlan(value)).toEqual({ type: "unknown" })
  },
  "dispatch.unknown": (value) => {
    expect(parseDispatchOutcome(value)).toEqual({ type: "unknown" })
  },
}

describe("agent contract fixtures", () => {
  it("finds the fixtures", () => {
    expect(fixtures.length).toBeGreaterThan(0)
  })

  it("has a parser or a types-only entry for every contract", () => {
    for (const [name] of fixtures) {
      const [contract] = contractAndCase(name)
      expect(
        contract in PARSERS || TYPES_ONLY.has(contract),
        `${name}: no parser and not types-only`
      ).toBe(true)
    }
  })

  it("reads every known fixture unchanged", () => {
    for (const [name, value] of fixtures) {
      const parse = PARSERS[contractAndCase(name)[0]]
      if (!parse || isUnknownCase(name)) continue
      expect(parse(value), name).toEqual(value)
    }
  })

  it("reads every unknown variant into its catch-all", () => {
    for (const [name, value] of fixtures) {
      if (!isUnknownCase(name)) continue
      const check = UNKNOWN_CASES[name]
      expect(check, `${name}: no expectation for it here`).toBeDefined()
      check(value)
    }
  })

  it("splits every fixture instance id into kind and slug", () => {
    for (const [name, value] of fixtures) {
      if (contractAndCase(name)[0] !== "instance_summary") continue
      const { id } = value as InstanceSummary
      const parsed = defined(parseAgentInstanceId(id))
      expect(formatAgentInstanceId(parsed.kind, parsed.slug), name).toBe(id)
    }
  })
})

describe("parseAgentInstanceId", () => {
  it("reads a default and an added instance", () => {
    expect(parseAgentInstanceId("claude_code")).toEqual({
      kind: "claude_code",
      slug: null,
    })
    expect(parseAgentInstanceId("custom:my-agent@alt")).toEqual({
      kind: "custom:my-agent",
      slug: "alt",
    })
  })

  it("refuses an empty kind or an invalid slug", () => {
    for (const id of ["", "@work", "codex@", "codex@-x", "codex@Work"]) {
      expect(parseAgentInstanceId(id), id).toBeNull()
    }
    expect(parseAgentInstanceId(`codex@${"a".repeat(41)}`)).toBeNull()
  })
})

describe("parseSessionCapabilities", () => {
  it("reads missing and unknown fields as the least capable value", () => {
    const caps = parseSessionCapabilities({ fork: "teleport", compact: "yes" })
    expect(caps).toEqual({
      fork: "none",
      rewind: "none",
      compact: false,
      steering: "queue",
      steering_accepts_attachments: false,
      goal: false,
      async_tasks: false,
      prompt: { image: false, audio: false, embedded_context: false },
      mcp_delivery: "none",
      reads_own_mcp_config: false,
      own_titles: false,
      approval_enforcement: "agent",
      reports_rate_limits: false,
      context_usage: "none",
      resumes_after_background_work: false,
      out_of_turn_activity: false,
    })
  })
})

describe("parseSessionPatch", () => {
  it("keeps absent, null and set clearable fields apart", () => {
    expect(parseSessionPatch({})).toEqual({})
    expect(parseSessionPatch({ prompt_suggestion: null })).toEqual({
      prompt_suggestion: null,
    })
    expect(parseSessionPatch({ prompt_suggestion: "run it" })).toEqual({
      prompt_suggestion: "run it",
    })
  })
})
