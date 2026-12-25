import { describe, expect, it } from "vitest"

import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  needsSignIn,
  notInstalled,
  ready,
  readinessFixture,
  readinessFor,
} from "@/components/agents/readiness-row/test-fixtures"

import { runSetUpAll, type SetUpAllSteps } from "./set-up-all"

/**
 * A scripted backend: each fix moves the instance to the next snapshot in
 * its script (or leaves it as is), sign-in turns it ready unless told
 * otherwise, and every step is logged in the order it ran.
 */
function harness(
  initial: ReadinessSnapshot[],
  script: Partial<Record<AgentInstanceId, ReadinessSnapshot[]>> = {},
  options: { signInFails?: AgentInstanceId[] } = {}
) {
  const state = new Map(initial.map((s) => [s.instance, s]))
  const log: string[] = []
  let stopped = false
  const advance = (instance: AgentInstanceId) => {
    const next = script[instance]?.shift()
    if (next) state.set(instance, next)
  }
  const steps: SetUpAllSteps = {
    current: (instance) => state.get(instance),
    settled: async (instance) => {
      log.push(`settled ${instance}`)
      advance(instance)
      return state.get(instance)
    },
    apply: async (instance, fix: ReadinessFix) => {
      log.push(`apply ${instance} ${fix}`)
      advance(instance)
    },
    signIn: async (instance) => {
      log.push(`sign_in ${instance}`)
      if (!options.signInFails?.includes(instance)) {
        state.set(instance, ready(instance))
      }
    },
    stopped: () => stopped,
  }
  return {
    steps,
    log,
    stop: () => {
      stopped = true
    },
  }
}

describe("runSetUpAll", () => {
  it("fixes the featured agents one after another, in order", async () => {
    const { steps, log } = harness(
      [
        needsSignIn("claude_code"),
        notInstalled("codex"),
        ready("pi"),
        readinessFor("open_code", "blocked"), // too old → use_managed
        {
          ...notInstalled("gemini"),
          launch: { type: "blocked", reason: "disabled" },
          fix: "enable",
        },
      ],
      {
        codex: [needsSignIn("codex")],
        open_code: [ready("open_code")],
        gemini: [ready("gemini")],
      }
    )
    await runSetUpAll(
      ["claude_code", "codex", "pi", "open_code", "gemini"],
      steps
    )
    expect(log).toEqual([
      "sign_in claude_code",
      "apply codex install",
      "sign_in codex",
      "apply open_code use_managed",
      "apply gemini enable",
    ])
  })

  it("waits for an install to finish before the next step", async () => {
    const { steps, log } = harness(
      [readinessFixture("installing")], // codex, installing
      { codex: [needsSignIn("codex")] }
    )
    await runSetUpAll(["codex"], steps)
    expect(log).toEqual(["settled codex", "sign_in codex"])
  })

  it("moves on when the same fix comes back", async () => {
    const { steps, log } = harness(
      [needsSignIn("claude_code"), notInstalled("codex")],
      { codex: [ready("codex")] },
      { signInFails: ["claude_code"] }
    )
    await runSetUpAll(["claude_code", "codex"], steps)
    expect(log).toEqual(["sign_in claude_code", "apply codex install"])
  })

  it("leaves fixes only the user can make on the row", async () => {
    const { steps, log } = harness([
      readinessFor("claude_code", "install_failed", {
        fix: "choose_binary",
      }),
      readinessFixture("unknown_reason"), // kiro, unknown fix
    ])
    await runSetUpAll(["claude_code", "kiro"], steps)
    expect(log).toEqual([])
  })

  it("stops when the user stops it", async () => {
    const run = harness([needsSignIn("claude_code"), notInstalled("codex")])
    const signIn = run.steps.signIn
    run.steps.signIn = async (instance) => {
      await signIn(instance)
      run.stop()
    }
    await runSetUpAll(["claude_code", "codex"], run.steps)
    expect(run.log).toEqual(["sign_in claude_code"])
  })

  it("skips instances it has no snapshot for", async () => {
    const { steps, log } = harness([notInstalled("codex")], {
      codex: [ready("codex")],
    })
    await runSetUpAll(["claude_code", "codex"], steps)
    expect(log).toEqual(["apply codex install"])
  })
})
