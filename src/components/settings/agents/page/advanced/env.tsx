"use client"

import { useTranslations } from "next-intl"

import { formatEnv, parseEnvLines } from "../../sources/env-lines"
import { useAgentPage } from "../use-agents"
import { ConfigText } from "./config-text"

/** The variables every session of the agent is started with. */
export function EnvText() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, replaceEnv } = useAgentPage()
  return (
    <ConfigText
      field="env"
      title={t("envVars")}
      description={
        agent.agent_type === "zcode" ? t("zcode.runtimeHint") : undefined
      }
      stored={formatEnv(agent.env)}
      write={(text) => replaceEnv(agent.agent_type, parseEnvLines(text).env)}
      check={(text) => {
        const { badLines } = parseEnvLines(text)
        return badLines.length > 0
          ? t("fields.badLines", { lines: badLines.join(", ") })
          : null
      }}
      placeholder={"KEY1=VALUE1\nKEY2=VALUE2"}
      covered
      className="min-h-24"
    />
  )
}
