// OpenClaw's gateway, which it is told about in variables.

import type { AcpAgentInfo } from "@/lib/types"

import { findVariable, variablesOf } from "./config-json"
import type { EnvPatch } from "./use-agents"

const KEYS = {
  url: "OPENCLAW_GATEWAY_URL",
  token: "OPENCLAW_GATEWAY_TOKEN",
  sessionKey: "OPENCLAW_SESSION_KEY",
} as const

export type OpenClawGateway = Record<keyof typeof KEYS, string>

export function openClawGatewayOf(
  agent: Pick<AcpAgentInfo, "env" | "config_json">
): OpenClawGateway {
  const env = variablesOf(agent)
  return {
    url: findVariable(env, KEYS.url),
    token: findVariable(env, KEYS.token),
    sessionKey: findVariable(env, KEYS.sessionKey),
  }
}

export function openClawGatewayChange(gateway: OpenClawGateway): EnvPatch {
  return {
    [KEYS.url]: gateway.url.trim() || null,
    [KEYS.token]: gateway.token.trim() || null,
    [KEYS.sessionKey]: gateway.sessionKey.trim() || null,
  }
}
