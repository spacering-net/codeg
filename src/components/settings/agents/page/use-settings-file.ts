import type { AcpAgentInfo } from "@/lib/types"

import {
  configChange,
  parseConfigJsonText,
  withConfigChange,
  type JsonObject,
} from "./config-json"
import { isMaskedKey } from "./own-key"
import { useAgentPage, type EnvPatch } from "./use-agents"

export interface SettingsFileChange {
  /** Variables, which are kept in both places: a copy left behind in the file
   *  would win, one left behind in Codeg would come back. */
  env?: EnvPatch
  /** Keys of the file; `null` removes one. */
  config?: JsonObject
}

/** `patch` without the keys nobody typed: which of the two places has one
 *  can't be told from its mask, and the other one couldn't store that. */
function typedOnly(patch: EnvPatch): EnvPatch {
  return Object.fromEntries(
    Object.entries(patch).filter(
      ([, value]) => value === null || !isMaskedKey(value)
    )
  )
}

/**
 * Changes the settings file of an agent that has its variables in it too
 * (Claude Code, Gemini CLI): only what moved is written, so the rest of the
 * file stays as it is. `eager` as for the other writes.
 */
export function useSettingsFile(): (
  change: (agent: AcpAgentInfo) => SettingsFileChange,
  eager?: boolean
) => Promise<void> {
  const { agent, writeConfig } = useAgentPage()
  return (change, eager) =>
    writeConfig(
      agent.agent_type,
      (now) => {
        const { config: held, error } = parseConfigJsonText(
          now.config_json ?? ""
        )
        // Written over, it would lose what couldn't be read.
        if (error) throw new Error(error)
        const asked = change(now)
        const env = typedOnly(asked.env ?? {})
        const next = withConfigChange(held, { ...asked.config, env })
        const moved = configChange(held, next)
        const variables = Object.keys(env).length > 0
        if (!variables && !moved) return null
        return {
          ...(variables ? { env } : {}),
          ...(moved ? { params: { config_json: JSON.stringify(moved) } } : {}),
          known: { config_json: JSON.stringify(next, null, 2) },
        }
      },
      eager
    )
}
