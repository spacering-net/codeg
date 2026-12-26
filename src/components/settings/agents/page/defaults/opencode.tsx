"use client"

import { type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ExternalLink } from "lucide-react"

import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import {
  OPENCODE_NUMBER_FIELDS,
  OPENCODE_TOGGLE_DEFAULTS,
  OPENCODE_UPDATE_MODES,
  parseOpenCodeNumberInput,
  readOpenCodeBehavior,
  removeIgnoredLegacyKeys,
  setOpenCodeDefaultAgent,
  setOpenCodeNumber,
  setOpenCodeToggle,
  setOpenCodeUpdate,
  type OpenCodeNumberField,
  type OpenCodeToggleField,
  type OpenCodeUpdateMode,
} from "@/lib/opencode-behavior"
import { setMainModel, setSmallModel } from "@/lib/opencode-connect"
import { isOpenCodeConfigEditable } from "@/lib/opencode-permissions"

import { extractOpenCodeConfigValues } from "../opencode"
import { OpenCodeModelCombobox } from "../opencode-model-combobox"
import { SelectSetting, SwitchSetting, TextSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"
import { useOpenCodeConfig } from "../use-opencode-config"
import { useOpenCodeProviders } from "../use-opencode-providers"
import { OWN_MODELS_ID } from "./own-models"

const DOCS_URL = "https://opencode.ai/v2/docs/config"

/** A value a hint quotes, set the way the field takes it. */
const hintLiteral = (chunks: ReactNode) => (
  <code dir="ltr" className="rounded bg-muted px-1 font-mono break-words">
    {chunks}
  </code>
)

const UPDATE_LABEL = {
  auto: "openCode.behavior.autoUpdateOn",
  notify: "openCode.behavior.autoUpdateNotify",
  disable: "openCode.behavior.autoUpdateOff",
} as const satisfies Record<OpenCodeUpdateMode, string>

const TOGGLES = [
  {
    field: "snapshots",
    label: "openCode.behavior.snapshot",
    hint: "openCode.behavior.snapshotHint",
  },
  {
    field: "compaction.auto",
    label: "openCode.behavior.compactionAuto",
    hint: "openCode.behavior.compactionAutoHint",
  },
  {
    field: "compaction.background",
    label: "openCode.behavior.backgroundCompaction",
    hint: "openCode.behavior.backgroundCompactionHint",
  },
  {
    field: "experimental.todo",
    label: "openCode.behavior.todo",
    hint: "openCode.behavior.todoHint",
  },
] as const satisfies ReadonlyArray<{
  field: OpenCodeToggleField
  label: string
  hint: string
}>

const NUMBER_LABEL = {
  "experimental.subagent_depth": "openCode.behavior.fields.subagentDepth",
  "compaction.keep.tokens": "openCode.behavior.fields.preserveRecentTokens",
  "compaction.buffer": "openCode.behavior.fields.reserved",
  "tool_output.max_lines": "openCode.behavior.fields.maxLines",
  "tool_output.max_bytes": "openCode.behavior.fields.maxBytes",
} as const satisfies Record<OpenCodeNumberField, string>

const NUMBER_HINT = {
  "experimental.subagent_depth": "openCode.behavior.hints.subagentDepth",
  "compaction.keep.tokens": "openCode.behavior.hints.preserveRecentTokens",
  "compaction.buffer": "openCode.behavior.hints.reserved",
  "tool_output.max_lines": "openCode.behavior.hints.maxLines",
  "tool_output.max_bytes": "openCode.behavior.hints.maxBytes",
} as const satisfies Record<OpenCodeNumberField, string>

/**
 * OpenCode's models, and the keys of its config that shape a session: which
 * agent it starts in, how it compacts, how much tool output it keeps. A value
 * that is not set has no key in the file, which then follows OpenCode's own
 * default.
 */
export function OpenCodeDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { save } = useAgentPage()
  const { text, edit, change } = useOpenCodeConfig()
  const { models } = useOpenCodeProviders(text)
  const { model, smallModel } = extractOpenCodeConfigValues(text)
  const view = readOpenCodeBehavior(text)
  const editable = isOpenCodeConfigEditable(text)
  const locked = !editable || view.invalid

  return (
    <>
      {editable ? null : (
        <SettingsError>
          {t("openCode.permissions.unparsableConfig")}
        </SettingsError>
      )}
      <SettingCard id={OWN_MODELS_ID} tabIndex={-1}>
        <SettingRow title={t("openCode.mainModel")}>
          <OpenCodeModelCombobox
            value={model}
            onValueChange={(next) =>
              void save(change((config) => setMainModel(config, next)))
            }
            groups={models}
            placeholder="provider/model-id"
          />
        </SettingRow>
        <SettingRow title={t("openCode.smallModel")}>
          <OpenCodeModelCombobox
            value={smallModel}
            onValueChange={(next) =>
              void save(change((config) => setSmallModel(config, next)))
            }
            groups={models}
            placeholder="provider/model-id"
          />
        </SettingRow>
      </SettingCard>

      <SettingGroup
        title={t("openCode.behavior.title")}
        description={t("openCode.behavior.description")}
        control={
          <BrowserLink
            href={DOCS_URL}
            className="inline-flex shrink-0 items-center gap-1 text-xs text-primary hover:underline"
          >
            {t("openCode.behavior.docsLink")}
            <ExternalLink className="size-3" aria-hidden="true" />
          </BrowserLink>
        }
      >
        {editable && view.ignoredLegacyKeys.length > 0 ? (
          <div className="flex flex-wrap items-center justify-between gap-2 px-1">
            <p className="min-w-0 flex-1 text-xs leading-5 text-amber-600 dark:text-amber-400">
              {t("openCode.behavior.ignoredLegacyKeys", {
                keys: view.ignoredLegacyKeys.join(", "),
              })}
            </p>
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={locked}
              onClick={() => void save(edit(removeIgnoredLegacyKeys))}
            >
              {t("openCode.behavior.removeIgnoredLegacyKeys")}
            </Button>
          </div>
        ) : null}
        <SettingCard>
          <TextSetting
            field="opencode-default-agent"
            title={t("openCode.behavior.defaultAgent")}
            description={t("openCode.behavior.defaultAgentHint")}
            stored={view.defaultAgent}
            placeholder="build"
            short
            disabled={locked}
            write={(next) =>
              edit((now) => setOpenCodeDefaultAgent(now, next), false)
            }
          />
          <SelectSetting
            title={t("openCode.behavior.autoUpdate")}
            description={t("openCode.behavior.autoUpdateHint")}
            value={view.update ?? ""}
            disabled={locked}
            options={[
              { value: "", label: t("openCode.behavior.unset") },
              ...OPENCODE_UPDATE_MODES.map((mode) => ({
                value: mode,
                label: t(UPDATE_LABEL[mode]),
              })),
            ]}
            onChange={(mode) =>
              void save(
                edit((now) =>
                  setOpenCodeUpdate(
                    now,
                    (mode || null) as OpenCodeUpdateMode | null
                  )
                )
              )
            }
          />
          {TOGGLES.map(({ field, label, hint }) => (
            <SwitchSetting
              key={field}
              title={t(label)}
              description={t(hint)}
              checked={view.toggles[field] ?? OPENCODE_TOGGLE_DEFAULTS[field]}
              disabled={locked}
              onChange={(on) =>
                void save(
                  edit((now) =>
                    // Back to OpenCode's own default takes the key out.
                    setOpenCodeToggle(
                      now,
                      field,
                      on === OPENCODE_TOGGLE_DEFAULTS[field] ? null : on
                    )
                  )
                )
              }
            />
          ))}
          {OPENCODE_NUMBER_FIELDS.map(
            ({ field, placeholder, min, percent }) => (
              <TextSetting
                key={field}
                field={`opencode-${field}`}
                title={t(NUMBER_LABEL[field])}
                description={t.rich(NUMBER_HINT[field], { code: hintLiteral })}
                stored={view.numbers[field]?.toString() ?? ""}
                placeholder={placeholder}
                short
                disabled={locked}
                check={(raw) => {
                  const value = parseOpenCodeNumberInput(field, raw)
                  if (value === undefined) {
                    return percent
                      ? t("fields.notANumberOrShare")
                      : t("fields.notANumber")
                  }
                  return typeof value === "number" && value < min
                    ? t("fields.tooSmall", { min })
                    : null
                }}
                write={async (raw) => {
                  const value = parseOpenCodeNumberInput(field, raw)
                  if (value !== undefined) {
                    await edit(
                      (now) => setOpenCodeNumber(now, field, value),
                      false
                    )
                  }
                }}
              />
            )
          )}
        </SettingCard>
      </SettingGroup>
    </>
  )
}
