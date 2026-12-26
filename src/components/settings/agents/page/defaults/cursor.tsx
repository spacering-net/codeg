"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"

import { ProviderModelsRefreshButton } from "@/components/settings/provider-models"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import {
  Combobox,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
} from "@/components/ui/combobox"
import { acpCursorListModels } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import {
  decomposeCursorModelId,
  familyEffortValues,
  familyFastValues,
  familyThinkingValues,
  type CursorEffort,
  type CursorModelEntry,
} from "@/lib/cursor-model-variants"
import type { CursorSettings, CursorStructuredConfig } from "@/lib/types"

import {
  CURSOR_FORCE,
  CURSOR_MODEL,
  cursorFamilies,
  cursorModelIn,
  cursorModelWith,
  parseCursorRules,
} from "../cursor"
import { isVariableOn, variableSwitch } from "../env"
import { SelectSetting } from "../setting-fields"
import { AgentTextField } from "../text-field"
import { useAgentPage } from "../use-agents"
import { OWN_MODELS_ID } from "./own-models"

// Cursor's own names for its effort levels, as in its CLI: not translated, like
// the model names next to them.
const EFFORT_LABELS: Record<CursorEffort, string> = {
  none: "None",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra High",
  max: "Max",
}

const NO_SETTINGS: CursorSettings = {
  sandbox_mode: null,
  permissions_allow: [],
  permissions_deny: [],
}

export function CursorDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv, writeConfig } = useAgentPage()
  const settings = agent.cursor_settings ?? NO_SETTINGS
  const force = isVariableOn(agent.env, CURSOR_FORCE)

  const write = (
    config: CursorStructuredConfig,
    shown: Partial<CursorSettings>,
    eager?: boolean
  ) =>
    writeConfig(
      agent.agent_type,
      (now) => ({
        params: { cursor_structured: config },
        known: {
          cursor_settings: {
            ...(now.cursor_settings ?? NO_SETTINGS),
            ...shown,
          },
        },
      }),
      eager
    )
  const writeAllowed = (text: string) => {
    const rules = parseCursorRules(text)
    return write(
      { permissionsAllow: rules },
      { permissions_allow: rules },
      false
    )
  }
  const writeDenied = (text: string) => {
    const rules = parseCursorRules(text)
    return write({ permissionsDeny: rules }, { permissions_deny: rules }, false)
  }

  return (
    <>
      <CursorModel />
      <SettingCard>
        <SelectSetting
          title={t("cursor.permissionModeLabel")}
          description={
            force
              ? t("cursor.permissionModeHint")
              : t("cursor.permissionModeAskHint")
          }
          value={force ? "force" : "default"}
          options={[
            { value: "default", label: t("cursor.permissionModeDefault") },
            { value: "force", label: t("cursor.permissionModeForce") },
          ]}
          onChange={(mode) =>
            void save(
              writeEnv(
                agent.agent_type,
                variableSwitch(CURSOR_FORCE, mode === "force")
              )
            )
          }
        />
        <SelectSetting
          title={t("cursor.sandboxLabel")}
          value={settings.sandbox_mode ?? ""}
          options={[
            { value: "", label: t("cursor.optionDefault") },
            { value: "enabled", label: t("cursor.sandboxEnabled") },
            { value: "disabled", label: t("cursor.sandboxDisabled") },
          ]}
          onChange={(mode) =>
            void save(
              write({ sandboxMode: mode }, { sandbox_mode: mode || null })
            )
          }
        />
      </SettingCard>
      <SettingCard>
        <SettingRow
          title={t("cursor.allowRulesLabel")}
          description={t("cursor.permissionsDescription")}
        >
          <AgentTextField
            field="cursor-allow"
            label={t("cursor.allowRulesLabel")}
            stored={settings.permissions_allow.join("\n")}
            write={writeAllowed}
            placeholder={"Shell(git)\nRead(src/**)"}
            className="min-h-20"
          />
        </SettingRow>
        <SettingRow
          title={t("cursor.denyRulesLabel")}
          description={t("cursor.rulesSyntaxHint")}
        >
          <AgentTextField
            field="cursor-deny"
            label={t("cursor.denyRulesLabel")}
            stored={settings.permissions_deny.join("\n")}
            write={writeDenied}
            placeholder="Read(.env*)"
            className="min-h-20"
          />
        </SettingRow>
      </SettingCard>
    </>
  )
}

interface FamilyItem {
  value: string
  label: string
  isDefault: boolean
}

/**
 * The model a session starts on. The CLI lists every combination of thinking,
 * effort and Fast as an id of its own, around 200 of them: they are picked one
 * by one here, and the id they make is what is stored.
 */
function CursorModel() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv } = useAgentPage()
  const model = agent.env[CURSOR_MODEL] ?? ""
  const { models, reading, error, read } = useCursorModels(
    agent.installed_version !== null
  )

  const families = useMemo(() => cursorFamilies(models, model), [models, model])
  const { base, variant } = decomposeCursorModelId(model)
  const family = model
    ? families.find((candidate) => candidate.base === base)
    : undefined
  const items: FamilyItem[] = families.map((one) => ({
    value: one.base,
    label: one.label,
    isDefault: one.isDefault,
  }))

  const store = (next: string) => {
    if (next === model) return
    void save(writeEnv(agent.agent_type, { [CURSOR_MODEL]: next || null }))
  }
  const onOff = [
    { value: "false", label: t("cursor.variantOff") },
    { value: "true", label: t("cursor.variantOn") },
  ]

  return (
    <SettingCard id={OWN_MODELS_ID} tabIndex={-1}>
      <SettingRow
        title={t("cursor.modelTitle")}
        description={t("cursor.modelHint")}
        control={
          <ProviderModelsRefreshButton
            fetching={reading}
            onRefresh={() => void read()}
            label={t("cursor.loadModels")}
          />
        }
      >
        <Combobox
          // The text of the input is the picked model's again after a pick.
          key={base}
          items={items}
          value={items.find((item) => item.value === base) ?? null}
          onValueChange={(item: FamilyItem | null) => {
            const picked = families.find((one) => one.base === item?.value)
            store(picked ? cursorModelIn(picked, model) : "")
          }}
          isItemEqualToValue={(a: FamilyItem | null, b: FamilyItem | null) =>
            (a?.value ?? null) === (b?.value ?? null)
          }
        >
          <ComboboxInput
            aria-label={t("cursor.modelTitle")}
            placeholder={t("cursor.optionDefault")}
            showClear
          />
          <ComboboxContent>
            <ComboboxList>
              {(item: FamilyItem) => (
                <ComboboxItem key={item.value} value={item}>
                  <span className="truncate">{item.label}</span>
                  <span className="ms-auto flex shrink-0 items-center gap-1.5 ps-2 font-mono text-3xs text-muted-foreground">
                    {item.isDefault ? (
                      <span className="rounded bg-muted px-1 py-0.5 font-sans text-foreground/70">
                        {t("cursor.modelDefaultBadge")}
                      </span>
                    ) : null}
                    {item.value}
                  </span>
                </ComboboxItem>
              )}
            </ComboboxList>
            <ComboboxEmpty>{t("cursor.modelNoMatch")}</ComboboxEmpty>
          </ComboboxContent>
        </Combobox>
        {/* A combination that doesn't exist becomes the nearest one: the id is
            where that shows. */}
        {model && model !== base ? (
          <p className="font-mono text-2xs text-muted-foreground">{model}</p>
        ) : null}
        {error ? (
          <SettingsError>
            {t("cursor.modelsUnavailable")}: {error}
          </SettingsError>
        ) : null}
      </SettingRow>
      {/* Only what the family varies in. */}
      {family && familyThinkingValues(family).length > 1 ? (
        <SelectSetting
          title={t("cursor.modelThinkingLabel")}
          value={String(variant.thinking)}
          options={onOff}
          onChange={(value) =>
            store(
              cursorModelWith(family, model, { thinking: value === "true" })
            )
          }
        />
      ) : null}
      {family && familyEffortValues(family).length > 1 ? (
        <SelectSetting
          title={t("cursor.modelEffortLabel")}
          value={variant.effort ?? ""}
          options={familyEffortValues(family).map((effort) => ({
            value: effort ?? "",
            label: effort ? EFFORT_LABELS[effort] : t("cursor.optionDefault"),
          }))}
          onChange={(value) =>
            store(
              cursorModelWith(family, model, {
                effort: (value || null) as CursorEffort | null,
              })
            )
          }
        />
      ) : null}
      {family && familyFastValues(family).length > 1 ? (
        <SelectSetting
          title={t("cursor.modelFastLabel")}
          value={String(variant.fast)}
          options={onOff}
          onChange={(value) =>
            store(cursorModelWith(family, model, { fast: value === "true" }))
          }
        />
      ) : null}
    </SettingCard>
  )
}

/** The models of the account Cursor runs on, read once the section is open. */
function useCursorModels(installed: boolean) {
  const [models, setModels] = useState<CursorModelEntry[]>([])
  const [reading, setReading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const alive = useRef(true)

  const read = useCallback(async () => {
    setReading(true)
    setError(null)
    try {
      const listed = await acpCursorListModels()
      if (!alive.current) return
      setModels(
        listed.models.map(({ id, label, is_default }) => ({
          id,
          label: label || id,
          isDefault: is_default,
        }))
      )
      setError(listed.error)
    } catch (err) {
      if (alive.current) setError(toErrorMessage(err))
    } finally {
      if (alive.current) setReading(false)
    }
  }, [])

  useEffect(() => {
    alive.current = true
    // eslint-disable-next-line react-hooks/set-state-in-effect -- the first read of the list; its loading state is set first
    if (installed) void read()
    return () => {
      alive.current = false
    }
  }, [installed, read])

  return { models, reading, error, read }
}
