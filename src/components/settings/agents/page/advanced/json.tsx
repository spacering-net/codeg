"use client"

import { useTranslations } from "next-intl"

import { parseJsoncObject } from "@/lib/jsonc-edit"

import {
  configChange,
  envFromConfig,
  parseConfigJsonText,
  type JsonObject,
} from "../config-json"
import { useAgentPage, type EnvPatch } from "../use-agents"
import { ConfigText } from "./config-text"

function pretty(text: string | null): string {
  const { config, error } = parseConfigJsonText(text ?? "")
  if (error) return text ?? ""
  return Object.keys(config).length > 0 ? JSON.stringify(config, null, 2) : ""
}

/** The variables an edit of the file moved that the agent also has a copy of:
 *  the copy would come back once the file no longer has it. */
export function movedCopies(
  env: Record<string, string>,
  from: JsonObject,
  to: JsonObject
): EnvPatch | null {
  const before = envFromConfig(from)
  const after = envFromConfig(to)
  const patch: EnvPatch = {}
  for (const key of Object.keys({ ...before, ...after })) {
    if (key in env && before[key] !== after[key])
      patch[key] = after[key] ?? null
  }
  return Object.keys(patch).length > 0 ? patch : null
}

/** A settings file the agent shares with the terminal: what was changed in the
 *  text is written into it, a key taken out is removed. */
export function SettingsJson() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  const stored = pretty(agent.config_json)
  return (
    <ConfigText
      field="config"
      title={t("nativeJsonConfig")}
      path={agent.config_file_path}
      stored={stored}
      check={(text) => parseConfigJsonText(text).error}
      write={(text) => {
        // What was changed in the text, whatever the file holds by then.
        const from = parseConfigJsonText(stored).config
        const to = parseConfigJsonText(text).config
        const change = configChange(from, to)
        return writeConfig(
          agent.agent_type,
          (now) => {
            if (!change) return null
            const copies = movedCopies(now.env, from, to)
            return {
              params: { config_json: JSON.stringify(change) },
              ...(copies ? { env: copies } : {}),
              known: { config_json: text },
            }
          },
          false
        )
      }}
      placeholder={'{\n  "env": {\n    "KEY": "VALUE"\n  }\n}'}
    />
  )
}

/** A document of the agent's own, written as it is. */
export function WholeJson({
  description,
  placeholder,
}: {
  description?: string
  placeholder?: string
}) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  return (
    <ConfigText
      field="config"
      title={t("nativeJsonConfig")}
      description={description}
      path={agent.config_file_path}
      stored={agent.config_json ?? ""}
      check={(text) =>
        text.trim() ? parseConfigJsonText(text).error : t("fields.empty")
      }
      write={(text) =>
        writeConfig(
          agent.agent_type,
          () => ({
            params: { config_json: text },
            known: { config_json: text },
          }),
          false
        )
      }
      placeholder={placeholder}
    />
  )
}

/** OpenCode's file is JSONC: comments and all, it is written as it is. */
export function OpenCodeJson() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  return (
    <ConfigText
      field="config"
      title={t("openCode.nativeJsonConfig")}
      path={agent.config_file_path}
      stored={agent.config_json ?? ""}
      check={(text) => parseJsoncObject(text).error}
      write={(text) =>
        writeConfig(
          agent.agent_type,
          () => ({
            params: { config_json: text.trim() ? text : "{}" },
            known: { config_json: text },
          }),
          false
        )
      }
      placeholder={
        '{\n  "$schema": "https://opencode.ai/config.json",\n  "model": "google/gemini-3-pro-preview"\n}'
      }
    />
  )
}
