import { describe, expect, it, vi } from "vitest"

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
  it("installs side by side, signs in one after another", async () => {
    const { steps, log } = harness([])
    const state = new Map<AgentInstanceId, ReadinessSnapshot>()
    const finish = new Map<string, () => void>()
    steps.current = (instance) => state.get(instance) ?? notInstalled(instance)
    steps.apply = (instance, fix) => {
      log.push(`apply ${instance} ${fix}`)
      return new Promise((resolve) => {
        finish.set(`install ${instance}`, () => {
          state.set(instance, needsSignIn(instance))
          resolve()
        })
      })
    }
    steps.signIn = (instance) => {
      log.push(`sign_in ${instance}`)
      return new Promise((resolve) => {
        finish.set(`sign_in ${instance}`, () => {
          state.set(instance, ready(instance))
          resolve()
        })
      })
    }
    const run = runSetUpAll(["claude_code", "codex", "pi"], steps)
    // Nothing waits for another install.
    expect(log).toEqual([
      "apply claude_code install",
      "apply codex install",
      "apply pi install",
    ])

    // Whoever is installed first signs in first; the next one waits for it.
    log.length = 0
    finish.get("install pi")?.()
    await vi.waitFor(() => expect(log).toEqual(["sign_in pi"]))
    finish.get("install codex")?.()
    finish.get("install claude_code")?.()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(log).toEqual(["sign_in pi"])

    finish.get("sign_in pi")?.()
    await vi.waitFor(() => expect(log).toEqual(["sign_in pi", "sign_in codex"]))
    finish.get("sign_in codex")?.()
    await vi.waitFor(() => expect(log).toHaveLength(3))
    finish.get("sign_in claude_code")?.()
    await run
    expect(log).toEqual(["sign_in pi", "sign_in codex", "sign_in claude_code"])
  })

  it("applies each agent's own fixes, and one failure stops no other", async () => {
    const { steps, log } = harness(
      [
        notInstalled("claude_code"),
        readinessFor("codex", "blocked"), // too old → use_managed
        {
          ...notInstalled("pi"),
          launch: { type: "blocked", reason: "disabled" },
          fix: "enable",
        },
      ],
      {
        claude_code: [
          {
            ...notInstalled("claude_code"),
            install: { type: "failed", log: "no network" },
          },
        ],
        codex: [ready("codex")],
        pi: [needsSignIn("pi")],
      }
    )
    await runSetUpAll(["claude_code", "codex", "pi"], steps)
    expect(log).toEqual([
      "apply claude_code install",
      "apply codex use_managed",
      "apply pi enable",
      "sign_in pi",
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

  it("leaves an agent whose install was cancelled", async () => {
    const { steps, log } = harness([readinessFixture("installing")], {
      codex: [notInstalled("codex")],
    })
    await runSetUpAll(["codex"], steps)
    expect(log).toEqual(["settled codex"])
  })

  it("moves on when the same fix comes back", async () => {
    const { steps, log } = harness(
      [needsSignIn("claude_code"), notInstalled("codex")],
      { codex: [ready("codex")] },
      { signInFails: ["claude_code"] }
    )
    await runSetUpAll(["claude_code", "codex"], steps)
    expect(log).toEqual(["apply codex install", "sign_in claude_code"])
  })

  it("leaves fixes only the user can make on the row", async () => {
    const { steps, log } = harness([
      readinessFor("claude_code", "install_failed", {
        fix: "choose_binary",
      }),
      readinessFor("pi", "install_failed"), // Node.js: a web page
      readinessFixture("unknown_reason"), // kiro, unknown fix
    ])
    await runSetUpAll(["claude_code", "pi", "kiro"], steps)
    expect(log).toEqual([])
  })

  it("stopped, starts nothing new", async () => {
    const run = harness(
      [
        needsSignIn("claude_code"),
        needsSignIn("codex"),
        readinessFor("pi", "installing"),
      ],
      { pi: [needsSignIn("pi")] }
    )
    const signIn = run.steps.signIn
    run.steps.signIn = async (instance) => {
      await signIn(instance)
      run.stop()
    }
    await runSetUpAll(["claude_code", "codex", "pi"], run.steps)
    // The install that runs is left to finish; no other sign-in opens.
    expect(run.log).toEqual(["settled pi", "sign_in claude_code"])
  })

  it("skips instances it has no snapshot for", async () => {
    const { steps, log } = harness([notInstalled("codex")], {
      codex: [ready("codex")],
    })
    await runSetUpAll(["claude_code", "codex"], steps)
    expect(log).toEqual(["apply codex install"])
  })
})
