// The agent contract's golden fixtures, the ones the Rust side round-trips
// (`codeg-protocol/tests/fixtures/agent-contract`), for the cards' tests.
import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import {
  parseFailure,
  parseRequest,
  type AgentInstanceId,
  type Failure,
  type InstanceSummary,
} from "@/lib/agent-contract"
import { isTrustRequest, type TrustRequest } from "../trust-card"

const FIXTURE_DIR = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract"
)

/** `<name>.json`, unparsed. */
export function contractFixture(name: string): unknown {
  return JSON.parse(readFileSync(resolve(FIXTURE_DIR, `${name}.json`), "utf8"))
}

export function failureFixture(name: "usage_limit" | "credits"): Failure {
  const failure = parseFailure(contractFixture(`failure.${name}`))
  if (!failure) throw new Error(`failure.${name}.json is not a failure`)
  return failure
}

export function trustRequestFixture(
  name: "workspace_trust" | "hooks"
): TrustRequest {
  const request = parseRequest(contractFixture(`request.approval_${name}`))
  if (!request || !isTrustRequest(request)) {
    throw new Error(`request.approval_${name}.json asks for no trust`)
  }
  return request
}

/** An account that is there and turned on. */
export function account(
  id: AgentInstanceId,
  name: string,
  over: Partial<InstanceSummary> = {}
): InstanceSummary {
  return { id, name, enabled: true, ...over }
}
