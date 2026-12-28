import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import {
  parseReadinessSnapshot,
  type AgentInstanceId,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"

// The contract's golden readiness fixtures, the ones the Rust side
// round-trips (`codeg-protocol/tests/fixtures/agent-contract`).
const FIXTURE_DIR = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract"
)

export type ReadinessFixtureName =
  | "ready"
  | "checking"
  | "blocked"
  | "installing"
  | "install_failed"
  | "unknown_reason"

/** A `readiness.<name>.json` fixture, read the way the frontend reads it. */
export function readinessFixture(
  name: ReadinessFixtureName
): ReadinessSnapshot {
  const raw: unknown = JSON.parse(
    readFileSync(resolve(FIXTURE_DIR, `readiness.${name}.json`), "utf8")
  )
  const snapshot = parseReadinessSnapshot(raw)
  if (!snapshot) throw new Error(`readiness.${name}.json is not a snapshot`)
  return snapshot
}

/** A fixture moved onto another instance (and anything else overridden). */
export function readinessFor(
  instance: AgentInstanceId,
  name: ReadinessFixtureName,
  overrides: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return { ...readinessFixture(name), ...overrides, instance }
}

/** An instance Codeg didn't find: not installed, nothing about it known. */
export function notInstalled(instance: AgentInstanceId): ReadinessSnapshot {
  return {
    instance,
    launch: { type: "blocked", reason: "not_installed" },
    auth: "unknown",
    install: { type: "idle" },
    fix: "install",
  }
}

/** A ready instance with the given sign-in state. */
export function ready(
  instance: AgentInstanceId,
  auth: ReadinessSnapshot["auth"] = "signed_in"
): ReadinessSnapshot {
  return {
    instance,
    launch: { type: "ready" },
    auth,
    install: { type: "idle" },
    source: { origin: "codeg" },
    version: "1.0.0",
  }
}

/** Installed but signed out. */
export function needsSignIn(instance: AgentInstanceId): ReadinessSnapshot {
  return {
    instance,
    launch: { type: "blocked", reason: "needs_sign_in" },
    auth: "signed_out",
    install: { type: "idle" },
    fix: "sign_in",
    source: { origin: "mine", path: `/usr/local/bin/${instance}` },
    version: "1.0.0",
  }
}
