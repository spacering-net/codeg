import { useTranslations } from "next-intl"

import { parseJsoncObject } from "@/lib/jsonc-edit"

import { patchOpenCodeConfigText } from "./opencode"
import { useAgentPage } from "./use-agents"

/** OpenCode's config file, and the ways to change it, each worked out on the
 *  text that is stored by then. Both reject when that can't be read: it is
 *  mended by hand then. */
export interface OpenCodeConfigFile {
  text: string
  /** Changes the text; `eager` as for the other writes. */
  edit: (change: (text: string) => string, eager?: boolean) => Promise<void>
  /** Changes one thing in it, which leaves the user's comments and formatting
   *  alone. */
  change: (mutator: (config: Record<string, unknown>) => void) => Promise<void>
}

export function useOpenCodeConfig(): OpenCodeConfigFile {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  const refuse = (reason: string) =>
    new Error(`${t("errors.openCodeConfigUnreadable")} ${reason}`)
  const edit: OpenCodeConfigFile["edit"] = (change, eager) =>
    writeConfig(
      agent.agent_type,
      (now) => {
        const text = now.config_json ?? ""
        const { error } = parseJsoncObject(text)
        if (error) throw refuse(error)
        const next = change(text)
        return next === text
          ? null
          : { params: { config_json: next }, known: { config_json: next } }
      },
      eager
    )
  return {
    text: agent.config_json ?? "",
    edit,
    change: (mutator) =>
      edit((text) => {
        const next = patchOpenCodeConfigText(text, mutator)
        if (next.error) throw refuse(next.error)
        return next.configText
      }),
  }
}
