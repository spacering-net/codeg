"use client"

import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"
import { acpUpdateHermesConfig, acpUpdateKimiCodeConfig } from "@/lib/api"

import { hermesConfigOf } from "../hermes"
import { kimiConfigOf, withKimiToml } from "../kimi"
import { PI_FOLDERS, isRelativePiFolder } from "../pi"
import { TextSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"
import { ConfigText } from "./config-text"

export function HermesYaml() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, write } = useAgentPage()
  return (
    <ConfigText
      field="hermes-yaml"
      title="config.yaml"
      description={t("hermes.rawConfigHint")}
      path={agent.config_file_path}
      stored={agent.hermes_config_yaml ?? ""}
      write={(text) =>
        write(
          agent.agent_type,
          (now) =>
            acpUpdateHermesConfig({
              provider: hermesConfigOf(now.config_json).provider,
              rawConfigYaml: text,
            }),
          () => ({ hermes_config_yaml: text }),
          false
        )
      }
      placeholder={
        "model:\n  provider: openrouter\n  default: moonshotai/kimi-k2"
      }
    />
  )
}

export function GrokToml() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  return (
    <ConfigText
      field="grok-toml"
      title={t("grok.configTomlNative")}
      description={t("grok.configTomlHint")}
      path={agent.config_file_path}
      stored={agent.grok_config_toml ?? ""}
      write={(text) =>
        writeConfig(
          agent.agent_type,
          () => ({
            params: { grok_config_toml: text },
            known: { grok_config_toml: text },
          }),
          false
        )
      }
      placeholder={t("grok.configTomlPlaceholder")}
    />
  )
}

export function CursorJson() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  return (
    <ConfigText
      field="cursor-json"
      title="cli-config.json"
      description={t("cursor.advancedHint")}
      path={agent.config_file_path}
      stored={agent.cursor_cli_config_json ?? ""}
      write={(text) =>
        writeConfig(
          agent.agent_type,
          () => ({
            params: { cursor_cli_config_json: text },
            known: { cursor_cli_config_json: text },
          }),
          false
        )
      }
    />
  )
}

export function KimiToml() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, write } = useAgentPage()
  return (
    <ConfigText
      field="kimi-toml"
      title="config.toml"
      description={t("kimiCode.rawEditorWarning")}
      path={agent.config_file_path}
      stored={kimiConfigOf(agent.config_json).rawConfigToml ?? ""}
      write={(text) =>
        write(
          agent.agent_type,
          () => acpUpdateKimiCodeConfig({ mode: "raw", rawConfigToml: text }),
          (now) => ({ config_json: withKimiToml(now.config_json, text) }),
          false
        )
      }
      placeholder={t("kimiCode.rawEditorPlaceholder")}
    />
  )
}

/** Where pi keeps its settings and its sessions. */
export function PiFolders() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeEnv } = useAgentPage()
  const folder = (key: string) => ({
    stored: agent.env[key] ?? "",
    write: (text: string) =>
      writeEnv(agent.agent_type, { [key]: text.trim() || null }, false),
  })
  return (
    <SettingCard>
      <TextSetting
        field="pi-config-dir"
        title={t("pi.configDirLabel")}
        description={`${t("pi.runtimeDescription")} ${t("pi.configDirSkillsNote")}`}
        placeholder="~/.pi/agent"
        check={(text) =>
          isRelativePiFolder(text) ? t("pi.relativeAgentDir") : null
        }
        {...folder(PI_FOLDERS.config)}
      />
      <TextSetting
        field="pi-session-dir"
        title={t("pi.sessionDirLabel")}
        description={t("pi.dirHistoryNote")}
        placeholder="~/.pi/agent/sessions"
        {...folder(PI_FOLDERS.sessions)}
      />
    </SettingCard>
  )
}
