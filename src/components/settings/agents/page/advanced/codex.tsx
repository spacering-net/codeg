"use client"

import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"
import {
  describeCodexSaveError,
  type CodexCatalogTranslator,
} from "@/lib/codex-catalog-error"
import { parseCodexModelConfig } from "@/lib/types"

import {
  codexListIsManaged,
  extractCodexImportantValues,
  patchCodexSuppressUnstableFeaturesWarning,
} from "../codex"
import { SwitchSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"
import { codexTomlParams, useCodexToml } from "../use-codex-toml"
import { ConfigText } from "./config-text"

export function CodexFiles() {
  const t = useTranslations("AcpAgentSettings")
  const tCatalog = useTranslations(
    "CodexModelEditor.catalogSource"
  ) as unknown as CodexCatalogTranslator
  const { agent, save, writeConfig } = useAgentPage()
  const { toml, writeToml } = useCodexToml()
  const { suppressUnstableFeaturesWarning } = extractCodexImportantValues(toml)
  const managed = codexListIsManaged(
    parseCodexModelConfig(agent.codex_model_catalog)
  )

  return (
    <>
      <SettingCard>
        <SwitchSetting
          title={t("codex.suppressUnstableFeaturesWarning")}
          description={t("codex.suppressUnstableFeaturesWarningHint")}
          checked={suppressUnstableFeaturesWarning}
          onChange={(on) =>
            void save(
              writeToml((now) =>
                patchCodexSuppressUnstableFeaturesWarning(now, on)
              )
            )
          }
        />
      </SettingCard>
      <ConfigText
        field="codex-toml"
        title={t("codex.configTomlNative")}
        description={managed ? t("codex.managedKeysHint") : undefined}
        path={agent.config_file_path}
        stored={toml}
        write={(text) =>
          writeConfig(
            agent.agent_type,
            () => ({
              params: codexTomlParams(agent, text),
              known: { codex_config_toml: text },
            }),
            false
          )
        }
        describeError={(error) => describeCodexSaveError(error, tCatalog)}
        placeholder={'model = "gpt-6.3-astra"\nmodel_reasoning_effort = "high"'}
      />
    </>
  )
}
