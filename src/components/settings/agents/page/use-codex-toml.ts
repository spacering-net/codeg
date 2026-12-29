import type { AcpAgentInfo } from "@/lib/types"

import { useAgentPage, type AgentConfigParams } from "./use-agents"

/** What stores `next` as Codex's config.toml. The text it became that from
 *  tells the backend which keys were moved. */
export function codexTomlParams(
  agent: AcpAgentInfo,
  next: string
): Pick<AgentConfigParams, "codex_config_toml" | "codex_config_toml_baseline"> {
  return {
    codex_config_toml: next,
    codex_config_toml_baseline: agent.codex_config_toml ?? "",
  }
}

/** Codex's config.toml, and the way to change a key of it: `change` makes the
 *  new text of the one that is stored by then. `eager` as for `writeConfig`. */
export function useCodexToml(): {
  toml: string
  writeToml: (
    change: (toml: string) => string,
    eager?: boolean
  ) => Promise<void>
} {
  const { agent, writeConfig } = useAgentPage()
  return {
    toml: agent.codex_config_toml ?? "",
    writeToml: (change, eager = true) =>
      writeConfig(
        agent.agent_type,
        (now) => {
          const toml = now.codex_config_toml ?? ""
          const next = change(toml)
          return next === toml
            ? null
            : {
                params: codexTomlParams(now, next),
                known: { codex_config_toml: next },
              }
        },
        eager
      ),
  }
}
