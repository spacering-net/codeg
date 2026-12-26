"use client"

import type { ComponentType } from "react"
import { useTranslations } from "next-intl"

import type { BuiltinAgentType } from "@/lib/types"

import { useAgentPage } from "../use-agents"
import { CodexFiles } from "./codex"
import { ConfigFileRow } from "./config-text"
import { EnvText } from "./env"
import { CursorJson, GrokToml, HermesYaml, KimiToml, PiFolders } from "./files"
import { OpenCodeJson, SettingsJson, WholeJson } from "./json"

function AntigravityFile() {
  const t = useTranslations("AcpAgentSettings")
  return <ConfigFileRow hint={t("antigravity.settingsFileHint")} />
}

function ClineJson() {
  return (
    <WholeJson
      placeholder={
        '{\n  "apiProvider": "anthropic",\n  "apiKey": "sk-...",\n  "model": "claude-sonnet-5-6"\n}'
      }
    />
  )
}

function QoderJson() {
  const t = useTranslations("AcpAgentSettings")
  return <WholeJson description={t("qoder.advancedHint")} />
}

/** The files of each agent; any other shows where its own is. */
const FILES: Partial<Record<BuiltinAgentType, ComponentType>> = {
  antigravity: AntigravityFile,
  claude_code: SettingsJson,
  cline: ClineJson,
  codex: CodexFiles,
  cursor: CursorJson,
  gemini: SettingsJson,
  grok: GrokToml,
  hermes: HermesYaml,
  kimi_code: KimiToml,
  open_code: OpenCodeJson,
  pi: PiFolders,
  qoder: QoderJson,
}

export function AgentAdvancedSection() {
  const { agent } = useAgentPage()
  const Files = FILES[agent.agent_type as BuiltinAgentType] ?? ConfigFileRow
  return (
    <>
      <EnvText />
      <Files />
    </>
  )
}
