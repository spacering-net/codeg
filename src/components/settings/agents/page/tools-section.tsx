"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import { CustomAgentMcpToggle } from "@/components/settings/custom-agent-mcp-toggle"
import { CustomAgentSkillsToggle } from "@/components/settings/custom-agent-skills-toggle"
import { OpenCodePermissionsSection } from "@/components/settings/opencode-permissions-section"
import { OpencodePluginsModal } from "@/components/settings/opencode-plugins-modal"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import { customAgentId } from "@/lib/types"

import { extractCodexImportantValues, patchCodexConfigTomlText } from "./codex"
import { handlesHostTools, hostToolsChange } from "./env"
import { SwitchSetting } from "./setting-fields"
import { useAgentPage } from "./use-agents"
import { useCodexToml } from "./use-codex-toml"
import { useOpenCodeConfig } from "./use-opencode-config"

export function AgentToolsSection() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv } = useAgentPage()
  const customId = customAgentId(agent.agent_type)

  return (
    <>
      <SettingCard>
        <SwitchSetting
          title={t("hostTools.label")}
          description={
            // Codeg's own agents never hand their files and commands over;
            // there the switch only withholds Codeg's tools.
            agent.distribution_type === "native"
              ? t("hostTools.nativeDescription", { agent: agent.name })
              : t("hostTools.description")
          }
          checked={handlesHostTools(agent)}
          onChange={(on) =>
            void save(writeEnv(agent.agent_type, hostToolsChange(on)))
          }
        />
        {agent.agent_type === "codex" ? <CodexQuestions /> : null}
      </SettingCard>
      {agent.agent_type === "open_code" ? <OpenCodeTools /> : null}
      {customId ? (
        <>
          <CustomAgentMcpToggle registryId={customId} />
          <CustomAgentSkillsToggle registryId={customId} />
        </>
      ) : null}
    </>
  )
}

/** Codex refuses its own `request_user_input` tool outside Plan mode, so no
 *  question card would appear in an ordinary turn (openai/codex#24750). */
function CodexQuestions() {
  const t = useTranslations("AcpAgentSettings")
  const { save } = useAgentPage()
  const { toml, writeToml } = useCodexToml()
  const { defaultModeRequestUserInput } = extractCodexImportantValues(toml)
  return (
    <SwitchSetting
      title={t("codex.enableDefaultModeRequestUserInput")}
      description={t("codex.enableDefaultModeRequestUserInputHint")}
      checked={defaultModeRequestUserInput}
      onChange={(on) =>
        void save(
          writeToml((now) =>
            patchCodexConfigTomlText(now, { defaultModeRequestUserInput: on })
          )
        )
      }
    />
  )
}

function OpenCodeTools() {
  const t = useTranslations("AcpAgentSettings")
  const { save, refresh } = useAgentPage()
  const { text, edit } = useOpenCodeConfig()
  const [pluginsOpen, setPluginsOpen] = useState(false)
  return (
    <>
      <SettingCard>
        <SettingRow
          title={t("opencodePlugins.title")}
          description={t("opencodePlugins.description")}
          control={
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setPluginsOpen(true)}
            >
              {t("opencodePlugins.manage")}
            </Button>
          }
        />
      </SettingCard>
      <OpenCodePermissionsSection
        configText={text}
        onChange={(change) => void save(edit(change))}
      />
      <OpencodePluginsModal
        open={pluginsOpen}
        onOpenChange={setPluginsOpen}
        onCompleted={() => void refresh()}
      />
    </>
  )
}
