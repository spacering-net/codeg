"use client"

import { useMemo } from "react"
import { useTranslations } from "next-intl"

import { CodexModelListEditor } from "@/components/settings/codex-model-list-editor"
import {
  CodexSavePreview,
  type CodexCatalogEndpoint,
} from "@/components/settings/codex-catalog-source"
import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import {
  describeCodexSaveError,
  type CodexCatalogTranslator,
} from "@/lib/codex-catalog-error"
import {
  parseCodexModelConfig,
  serializeCodexModelConfig,
  type CodexModelConfig,
  type CodexSandboxSettings,
} from "@/lib/types"

import {
  CODEX_LARGE_CONTEXT_WINDOW,
  codexContextLimitsOf,
  codexListIsManaged,
  codexPromptSuggestions,
  codexPromptSuggestionsChange,
  codexRouteOf,
  extractCodexImportantValues,
  parseCodexTokens,
  patchCodexConfigTomlText,
  setCodexContextLimit,
} from "../codex"
import {
  CODEX_APPROVAL_POLICY_VALUES,
  CODEX_GRANULAR_KEYS,
  CODEX_RETIRED_APPROVAL_POLICY,
  CODEX_SANDBOX_MODE_VALUES,
  CODEX_WORKSPACE_SWITCHES,
  codexApprovalChange,
  codexSandboxModeChange,
  codexSandboxOf,
  codexWorkspaceSwitchChange,
  codexWorkspaceWriteApplies,
  codexWritableRootsChange,
  firstRelativeWritableRoot,
  type CodexSandboxChange,
  type CodexWorkspaceSwitch,
} from "../codex-sandbox"
import { SaveRow, useSaveState } from "../save-row"
import { SelectSetting, SwitchSetting, TextSetting } from "../setting-fields"
import { useFormDraft } from "../text-drafts"
import { AgentTextField } from "../text-field"
import { updateTomlRootStringKey } from "../toml-text"
import { useAgentPage } from "../use-agents"
import { codexTomlParams, useCodexToml } from "../use-codex-toml"
import { OwnModels } from "./own-models"
import { SafetyChecksSetting } from "./safety-checks"

export function CodexDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv } = useAgentPage()
  const { toml, writeToml } = useCodexToml()
  const { provider, byKey } = codexRouteOf(toml, agent.codex_auth_json ?? "")

  return (
    <>
      <CodexSandboxFields />
      <CodexContextFields />
      <SettingCard>
        <SafetyChecksSetting description={t("safetyChecks.codexHint")} />
        <SwitchSetting
          title={t("promptSuggestions")}
          description={t("promptSuggestionsHint")}
          checked={codexPromptSuggestions(agent)}
          onChange={(on) =>
            void save(
              writeEnv(agent.agent_type, codexPromptSuggestionsChange(on))
            )
          }
        />
        {provider !== null && byKey ? (
          <SwitchSetting
            title={t("codex.enableWebsocket")}
            description={t("codex.enableWebsocketHint")}
            checked={extractCodexImportantValues(toml).supportsWebsockets}
            onChange={(on) =>
              void save(
                writeToml((now) => {
                  // The provider may be another one by now, or none.
                  const { provider: used } = codexRouteOf(now, "")
                  return used === null
                    ? now
                    : patchCodexConfigTomlText(now, {
                        modelProvider: used,
                        supportsWebsockets: on,
                      })
                })
              )
            }
          />
        ) : null}
      </SettingCard>
      {/* A ChatGPT sign-in runs on Codex's own list. */}
      {byKey ? <CodexOwnModels /> : null}
    </>
  )
}

const WORKSPACE_SWITCH_LABEL = {
  network_access: "codex.networkAccessLabel",
  exclude_tmpdir_env_var: "codex.excludeTmpdirLabel",
  exclude_slash_tmp: "codex.excludeSlashTmpLabel",
} as const satisfies Record<CodexWorkspaceSwitch, string>

/** The mode a session starts in; one picked in the composer carries its own
 *  policy and wins over these keys. */
function CodexSandboxFields() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeConfig } = useAgentPage()
  const held = codexSandboxOf(agent.codex_sandbox_settings)
  const shadowed = held.shadowed_by_default_permissions
  const policy = held.granular ? "granular" : (held.approval_policy ?? "")
  const retired = policy === CODEX_RETIRED_APPROVAL_POLICY
  const { workspace_write: workspace, granular } = held

  const write = (
    change: (now: CodexSandboxSettings) => CodexSandboxChange,
    eager = true
  ) =>
    writeConfig(
      agent.agent_type,
      (now) => {
        const { patch, shown } = change(
          codexSandboxOf(now.codex_sandbox_settings)
        )
        return {
          params: { codex_sandbox: patch },
          known: { codex_sandbox_settings: shown },
        }
      },
      eager
    )
  const change = (next: (now: CodexSandboxSettings) => CodexSandboxChange) =>
    void save(write(next))

  return (
    <SettingGroup
      title={t("codex.sandboxGroupTitle")}
      description={t("codex.sandboxGroupHint")}
    >
      {shadowed ? (
        <Warning>{t("codex.sandboxShadowedWarning")}</Warning>
      ) : held.has_permissions_table ? (
        <Warning>{t("codex.sandboxPermissionsTableWarning")}</Warning>
      ) : null}
      <SettingCard>
        <SelectSetting
          title={t("codex.approvalPolicyLabel")}
          value={policy}
          options={[
            { value: "", label: t("codex.approvalPolicyUnset") },
            ...CODEX_APPROVAL_POLICY_VALUES.map((value) => ({
              value,
              label: t(`codex.approvalPolicy_${value}`),
            })),
            // Named when config.toml holds it; it can't be picked.
            ...(retired
              ? [
                  {
                    value: CODEX_RETIRED_APPROVAL_POLICY,
                    label: t("codex.approvalPolicy_untrusted"),
                    disabled: true,
                  },
                ]
              : []),
          ]}
          onChange={(value) => change((now) => codexApprovalChange(now, value))}
        >
          {/* codex refuses to load a config carrying `untrusted`: no Codex
              session starts, here or in the Codex CLI. */}
          {retired ? (
            <SettingsError>
              {t("codex.approvalPolicyUntrustedRetired")}
            </SettingsError>
          ) : null}
        </SelectSetting>
        {granular ? (
          <>
            <p className="p-3 text-xs leading-5 text-muted-foreground">
              {t("codex.granularHint")}
            </p>
            {CODEX_GRANULAR_KEYS.map((key) => (
              <SwitchSetting
                key={key}
                title={t(`codex.granular_${key}`)}
                checked={granular[key]}
                onChange={(on) =>
                  change((now) =>
                    codexApprovalChange(now, "granular", {
                      ...(now.granular ?? granular),
                      [key]: on,
                    })
                  )
                }
              />
            ))}
          </>
        ) : null}
        <SelectSetting
          title={t("codex.sandboxModeLabel")}
          description={
            shadowed
              ? t("codex.sandboxModeHint")
              : `${t("codex.sandboxModeHint")} ${t("codex.sandboxModeSeedsPresetHint")}`
          }
          value={held.sandbox_mode ?? ""}
          disabled={shadowed}
          options={[
            { value: "", label: t("codex.sandboxModeUnset") },
            ...CODEX_SANDBOX_MODE_VALUES.map((value) => ({
              value,
              label: t(`codex.sandboxMode_${value}`),
            })),
          ]}
          onChange={(value) =>
            change((now) => codexSandboxModeChange(now, value))
          }
        />
        {codexWorkspaceWriteApplies(held.sandbox_mode) && !shadowed ? (
          <>
            <SettingRow
              title={t("codex.writableRootsLabel")}
              description={t("codex.writableRootsHint")}
            >
              <AgentTextField
                field="codex-writable-roots"
                label={t("codex.writableRootsLabel")}
                stored={workspace.writable_roots.join("\n")}
                write={(text) =>
                  write((now) => codexWritableRootsChange(now, text), false)
                }
                check={(text) => {
                  const path = firstRelativeWritableRoot(text)
                  return path
                    ? t("codex.sandboxRootsRelativeError", { path })
                    : null
                }}
                placeholder={"/Users/me/shared\n/srv/cache"}
                className="min-h-16"
              />
            </SettingRow>
            {(
              Object.keys(CODEX_WORKSPACE_SWITCHES) as CodexWorkspaceSwitch[]
            ).map((key) => (
              <SwitchSetting
                key={key}
                title={t(WORKSPACE_SWITCH_LABEL[key])}
                checked={workspace[key]}
                onChange={(on) =>
                  change((now) => codexWorkspaceSwitchChange(now, key, on))
                }
              />
            ))}
          </>
        ) : null}
      </SettingCard>
    </SettingGroup>
  )
}

function Warning({ children }: { children: string }) {
  return (
    <p className="px-1 text-xs leading-5 text-amber-600 dark:text-amber-400">
      {children}
    </p>
  )
}

/** How long a conversation may get before Codex compacts it. */
function CodexContextFields() {
  const t = useTranslations("AcpAgentSettings")
  const { save } = useAgentPage()
  const { toml, writeToml } = useCodexToml()
  const { contextWindow, autoCompactAt } = codexContextLimitsOf(toml)

  return (
    <SettingGroup title={t("codex.contextGroupTitle")}>
      <SettingCard>
        <SwitchSetting
          title={t("codex.largeContextLabel")}
          description={
            contextWindow === null ||
            contextWindow === CODEX_LARGE_CONTEXT_WINDOW
              ? t("codex.largeContextHint")
              : `${t("codex.largeContextHint")} ${t("codex.contextWindowSet", { tokens: contextWindow })}`
          }
          checked={(contextWindow ?? 0) >= CODEX_LARGE_CONTEXT_WINDOW}
          onChange={(on) =>
            void save(
              writeToml((now) =>
                setCodexContextLimit(
                  now,
                  "contextWindow",
                  on ? CODEX_LARGE_CONTEXT_WINDOW : null
                )
              )
            )
          }
        />
        <TextSetting
          field="codex-auto-compact"
          title={t("codex.autoCompactLabel")}
          description={t("codex.autoCompactHint")}
          stored={autoCompactAt?.toString() ?? ""}
          placeholder="800000"
          short
          check={(text) =>
            parseCodexTokens(text) === undefined
              ? t("codex.autoCompactError")
              : null
          }
          write={(text) =>
            writeToml(
              (now) =>
                setCodexContextLimit(
                  now,
                  "autoCompactAt",
                  parseCodexTokens(text) ?? null
                ),
              false
            )
          }
        />
      </SettingCard>
    </SettingGroup>
  )
}

/** The models Codex offers with its own settings and a key of its own. */
function CodexOwnModels() {
  const tCatalog = useTranslations(
    "CodexModelEditor.catalogSource"
  ) as unknown as CodexCatalogTranslator
  const { agent, writeConfig } = useAgentPage()
  const { toml } = useCodexToml()
  const auth = agent.codex_auth_json ?? ""
  const { apiBaseUrl, model } = extractCodexImportantValues(toml)
  const stored = parseCodexModelConfig(agent.codex_model_catalog)
  const form = useFormDraft<{ list: CodexModelConfig }>(
    agent.agent_type,
    "own-models",
    {
      // Codex's own list has its star in config.toml.
      list:
        model && !codexListIsManaged(stored)
          ? { ...stored, default: model }
          : stored,
    }
  )
  const { list } = form.value
  const state = useSaveState()
  const endpoint = useMemo<CodexCatalogEndpoint>(
    () => ({
      baseUrl: apiBaseUrl,
      keySource: { kind: "codexAuth" },
      showStatus: true,
    }),
    [apiBaseUrl]
  )

  const submit = () =>
    state.run(
      async () => {
        const catalog = serializeCodexModelConfig(list) ?? ""
        await writeConfig(
          agent.agent_type,
          (now) => {
            const stored = now.codex_config_toml ?? ""
            // With a list of its own, the catalog file and root `model` are
            // written from that list; without one the starred model is root
            // `model`.
            const next = codexListIsManaged(list)
              ? stored
              : updateTomlRootStringKey(
                  stored,
                  "model",
                  list.default ?? list.customs[0]?.slug ?? ""
                )
            return {
              params: {
                codex_model_catalog: catalog,
                ...(next === stored ? {} : codexTomlParams(now, next)),
              },
              known: { codex_model_catalog: catalog, codex_config_toml: next },
            }
          },
          false
        )
        form.saved(form.text)
      },
      (error) => describeCodexSaveError(error, tCatalog)
    )

  return (
    <OwnModels>
      <CodexModelListEditor
        value={list}
        onChange={(next) => form.change({ list: next })}
        endpoint={endpoint}
      />
      {form.dirty ? (
        <CodexSavePreview
          configToml={toml}
          authJson={auth}
          modelList={serializeCodexModelConfig(list) ?? ""}
        />
      ) : null}
      <SaveRow
        state={state}
        dirty={form.dirty}
        outdated={form.outdated}
        onSave={() => void submit()}
        onDiscard={form.discard}
      />
    </OwnModels>
  )
}
