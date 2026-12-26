// The switches among an agent's variables.

import type { AcpAgentInfo } from "@/lib/types"

import type { EnvPatch } from "./use-agents"

/** A switch kept in a variable, read as the launch reads it: only "1" and
 *  "true" are on. */
export function isVariableOn(
  env: Record<string, string>,
  key: string
): boolean {
  const value = (env[key] ?? "").trim().toLowerCase()
  return value === "1" || value === "true"
}

/** Both states are written out: a variable left out could still come from the
 *  environment Codeg runs in, and would then say something else than the
 *  switch. */
export function variableSwitch(key: string, on: boolean): EnvPatch {
  return { [key]: on ? "1" : "0" }
}

const HOST_TOOLS = "CODEG_ACP_HOST_TOOLS"

/**
 * Per-agent `env_json` knob deciding WHICH SIDE of the ACP connection reads
 * files and runs commands (`HostToolsPolicy`, Rust side). codeg advertises
 * `fs.readTextFile` / `terminal` by default, and an agent that sees them stops
 * using its own backends and delegates — so the work happens in CODEG's
 * process, outside any OS sandbox the agent applies to itself. Set to `agent`
 * and codeg advertises neither, so the agent does its own I/O and its own
 * sandbox covers it again (#436).
 *
 * Off is written as `default`, not left out: absent means what Codeg's own
 * environment says, where an operator may have it on.
 */
export function hostToolsChange(byAgent: boolean): EnvPatch {
  return { [HOST_TOOLS]: byAgent ? "agent" : "default" }
}

/** Whether the agent handles them itself: as the variable says, else as Codeg
 *  worked it out from its own environment. */
export function handlesHostTools(
  agent: Pick<AcpAgentInfo, "env" | "host_tools_agent_mode">
): boolean {
  const own = agent.env[HOST_TOOLS]?.trim()
  return own ? own === "agent" : agent.host_tools_agent_mode
}
