"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"

import { SourceModelField } from "@/components/settings/agents/sources/source-model-field"
import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"

import { useAgentPage } from "../use-agents"

/** What the details of an agent's own settings link to. */
export const OWN_MODELS_ID = "agent-own-models"

/**
 * The models an agent uses with its own settings. Those of a model provider
 * belong to the connection that uses it, and are edited there.
 */
export function OwnModels({ children }: { children: ReactNode }) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <SettingGroup
      id={OWN_MODELS_ID}
      tabIndex={-1}
      title={t("ownModels.title")}
      description={t("ownModels.description")}
      className="outline-none"
    >
      <SettingCard>
        <div className="@container flex flex-col gap-3 p-3">{children}</div>
      </SettingCard>
    </SettingGroup>
  )
}

/** The one model an agent starts on with its own settings, for an agent that
 *  has just that one. */
export function OwnModel({
  value,
  onChange,
  children,
}: {
  value: string
  onChange: (model: string) => void
  /** More rows of the same card. */
  children?: ReactNode
}) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  return (
    <SettingCard id={OWN_MODELS_ID} tabIndex={-1} className="outline-none">
      <SettingRow
        title={t("ownModels.one")}
        description={t("ownModels.description")}
        descriptionBelow
        control={
          <SourceModelField
            kind={agent.agent_type}
            source={agent.agent_type}
            value={value || null}
            noneLabel={t("ownModels.none", { name: agent.name })}
            onChange={(model) => onChange(model ?? "")}
          />
        }
      />
      {children}
    </SettingCard>
  )
}
