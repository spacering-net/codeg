"use client"

import { useMemo, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Loader2, Plug, Plus, RefreshCw, X } from "lucide-react"
import { toast } from "sonner"

import {
  OpenCodeConnectDialog,
  OpenCodeCustomProviderDialog,
  type OpenCodeConnectRequest,
} from "@/components/settings/opencode-connect-dialog"
import { ProviderModelsPicker } from "@/components/settings/provider-models"
import { SettingsError } from "@/components/shared/settings-section"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { opencodeConnectKey, opencodeDisconnectProvider } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import {
  applyCustomProvider,
  openCodeModelsProtocol,
  removeProviderFromConfig,
  setProviderEnabled,
  setWellKnownBaseUrl,
  type CustomProviderInput,
  type OpenCodeConnectedProvider,
} from "@/lib/opencode-connect"
import type { OpenCodeCredentialChange } from "@/lib/types"
import { cn } from "@/lib/utils"

import { ConfirmDialog } from "../confirm-dialog"
import {
  OPENCODE_PROVIDER_NPM_OPTIONS,
  applyOpenCodeBlock,
  buildOpenCodeNpmOptions,
  doubledModel,
  extractOpenCodeConfigValues,
  openCodeBlockDraft,
  withPickedModels,
  type OpenCodeModelDraft,
} from "../opencode"
import { useAgentPage } from "../use-agents"
import { useOpenCodeConfig } from "../use-opencode-config"
import { useOpenCodeProviders } from "../use-opencode-providers"
import {
  WayDialog,
  WayField,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

type OpenEditor =
  | { type: "connect"; id: string | null }
  | { type: "custom" }
  | { type: "block"; id: string }
  | { type: "delete"; id: string }

/**
 * OpenCode's providers: the ones it knows, connected with a key it keeps
 * itself, and the user's own, declared in its config. Everything here is
 * stored as it is done.
 */
export function OpenCodeWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, write, save } = useAgentPage()
  const file = useOpenCodeConfig()
  const providers = useOpenCodeProviders(file.text)
  const config = useMemo(
    () => extractOpenCodeConfigValues(file.text),
    [file.text]
  )
  const [editor, setEditor] = useState<OpenEditor | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const catalogIds = providers.catalog.map(({ id }) => id)
  const byId = new Map(providers.connected.map((one) => [one.id, one]))
  // A block of an id the catalog lists only changes that provider's address.
  // One without a block is OpenCode's own even while the catalog is missing.
  const known = providers.connected.filter(
    (one) => one.inCatalog || !one.hasConfigBlock
  )
  const own = config.providerIds.filter((id) => !catalogIds.includes(id))

  /** A change of OpenCode's credentials: what it left, and the sessions that
   *  go on with the old ones. */
  const credentials = async (work: () => Promise<OpenCodeCredentialChange>) => {
    let change: OpenCodeCredentialChange | null = null
    await write(agent.agent_type, async () => {
      change = await work()
      providers.setIntegrations(change.integrations)
      return change.stale_sessions
    })
    return change as OpenCodeCredentialChange | null
  }
  /** One at a time: each reads what the one before left. */
  const during = async (id: string, work: () => Promise<void>) => {
    setBusy(id)
    try {
      await work()
    } finally {
      setBusy(null)
    }
  }

  const connect = (request: OpenCodeConnectRequest) =>
    during(request.providerId, async () => {
      const { providerId: id, baseUrlOverride } = request
      if (baseUrlOverride !== undefined) {
        await file.change((next) =>
          setWellKnownBaseUrl(next, id, baseUrlOverride)
        )
      }
      if (request.apiKey) {
        await credentials(() =>
          opencodeConnectKey({
            integrationId: id,
            key: request.apiKey,
            answer: request.answer ?? null,
            replace: request.replace,
          })
        )
      }
      toast.success(t("toasts.providerConnected", { providerId: id }))
    })

  // The block first: OpenCode takes a key only for a provider it knows.
  const addOwn = (input: CustomProviderInput & { apiKey: string }) =>
    during(input.id, async () => {
      await file.change((next) => applyCustomProvider(next, input))
      if (input.apiKey) {
        await credentials(() =>
          opencodeConnectKey({
            integrationId: input.id,
            key: input.apiKey,
            replace: true,
          })
        )
      }
      toast.success(t("toasts.providerConnected", { providerId: input.id }))
    })

  // What names it in the config goes once nothing connects it any more: one
  // that is still reached through a variable keeps its models and rules.
  const disconnect = (provider: OpenCodeConnectedProvider) =>
    during(provider.id, async () => {
      const { id } = provider
      try {
        const change = await credentials(() => opencodeDisconnectProvider(id))
        const reached = change?.integrations.some(
          (one) => one.id === id && one.connections.length > 0
        )
        if (provider.hasConfigBlock || !reached) {
          await file.change((next) => removeProviderFromConfig(next, id))
        }
        toast.success(t("toasts.providerDisconnected", { providerId: id }))
      } catch (err) {
        toast.error(t("toasts.disconnectFailed", { providerId: id }), {
          description: toErrorMessage(err),
        })
      }
    })

  // Its key first: when that fails, the config is as it was.
  const remove = (id: string) =>
    during(id, async () => {
      if ((byId.get(id)?.credentialCount ?? 0) > 0) {
        await credentials(() => opencodeDisconnectProvider(id))
      }
      await file.change((next) => removeProviderFromConfig(next, id))
    })

  const enabledSwitch = (id: string, enabled: boolean) => (
    <Switch
      checked={enabled}
      aria-label={t("openCode.providerEnabledState", { providerId: id })}
      onCheckedChange={(on) =>
        void save(file.change((next) => setProviderEnabled(next, id, on)))
      }
    />
  )
  const reload = async () => {
    try {
      const count = await providers.reload()
      toast.success(t("toasts.catalogRefreshed", { count }))
    } catch (err) {
      toast.error(t("toasts.catalogRefreshFailed"), {
        description: toErrorMessage(err),
      })
    }
  }

  const editing = editor?.type === "connect" ? editor.id : null
  const loading = providers.integrationsLoading || !providers.catalogReady
  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      onClose={onClose}
    >
      {!providers.installed ? (
        <p className="text-xs leading-5 text-amber-600 dark:text-amber-400">
          {t("openCode.credentialsNeedInstall")}
        </p>
      ) : providers.integrationsError ? (
        <SettingsError>{providers.integrationsError}</SettingsError>
      ) : null}

      <Group
        title={t("openCode.connectedProviders")}
        actions={
          <>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={providers.catalogLoading}
              title={t("openCode.refreshCatalog")}
              aria-label={t("openCode.refreshCatalog")}
              onClick={() => void reload()}
            >
              <RefreshCw
                className={cn(
                  "size-3.5",
                  providers.catalogLoading && "animate-spin"
                )}
                aria-hidden="true"
              />
            </Button>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={busy !== null}
              onClick={() => setEditor({ type: "connect", id: null })}
            >
              <Plug className="size-3.5" aria-hidden="true" />
              {t("openCode.connectProvider")}
            </Button>
          </>
        }
        empty={
          loading
            ? t("openCode.connect.loading")
            : t("openCode.noConnectedProviders")
        }
      >
        {known.map((provider) => (
          <Row
            key={provider.id}
            name={provider.name}
            busy={busy === provider.id}
            detail={<Connection provider={provider} />}
          >
            {provider.connection !== "oauth" &&
            provider.connection !== "external" ? (
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy !== null}
                onClick={() => setEditor({ type: "connect", id: provider.id })}
              >
                {t("openCode.editConfig")}
              </Button>
            ) : null}
            {provider.credentialCount > 0 || provider.hasConfigBlock ? (
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy !== null}
                onClick={() => void disconnect(provider)}
              >
                {t("openCode.disconnect")}
              </Button>
            ) : null}
            {enabledSwitch(provider.id, provider.enabled)}
          </Row>
        ))}
      </Group>

      <Group
        title={t("openCode.advancedProviderConfig")}
        hint={t("openCode.customProviderConfigHint")}
        actions={
          <Button
            type="button"
            variant="outline"
            size="sm"
            // Its id must not be one the catalog has.
            disabled={busy !== null || providers.catalogLoading}
            onClick={() => setEditor({ type: "custom" })}
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {t("openCode.addCustomProvider")}
          </Button>
        }
        empty={t("openCode.emptyProvider")}
      >
        {own.map((id) => {
          const provider = config.providers[id]
          const connection = byId.get(id)
          return (
            <Row
              key={id}
              name={provider.name || id}
              busy={busy === id}
              detail={
                <>
                  <span>
                    {t("openCode.modelCount", { count: provider.modelCount })}
                  </span>
                  <span>
                    {connection?.connection === "env"
                      ? t("openCode.authKindEnv", {
                          name: connection.envName ?? "",
                        })
                      : (connection?.credentialCount ?? 0) > 0
                        ? t("openCode.keyStored")
                        : t("openCode.keyMissing")}
                  </span>
                </>
              }
            >
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy !== null || !providers.installed}
                onClick={() => setEditor({ type: "connect", id })}
              >
                {t("openCode.setApiKey")}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy !== null}
                onClick={() => setEditor({ type: "block", id })}
              >
                {t("openCode.editConfig")}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy !== null}
                onClick={() => setEditor({ type: "delete", id })}
              >
                {t("actions.delete")}
              </Button>
              {enabledSwitch(id, provider.enabled)}
            </Row>
          )
        })}
      </Group>

      <OpenCodeConnectDialog
        open={editor?.type === "connect"}
        onOpenChange={(open) => {
          if (!open) setEditor(null)
        }}
        integrations={providers.integrations}
        integrationsLoading={providers.integrationsLoading}
        integrationsError={
          providers.installed
            ? providers.integrationsError
            : t("openCode.credentialsNeedInstall")
        }
        catalog={providers.catalog}
        editProviderId={editing}
        editBaseUrl={(editing && config.providers[editing]?.baseUrl) || ""}
        baseUrlEditable={(id) => catalogIds.includes(id)}
        onConnect={connect}
      />
      <OpenCodeCustomProviderDialog
        open={editor?.type === "custom"}
        onOpenChange={(open) => {
          if (!open) setEditor(null)
        }}
        existingProviderIds={config.providerIds}
        catalogIds={catalogIds}
        onSubmit={addOwn}
      />
      {editor?.type === "block" && config.providers[editor.id] ? (
        <BlockDialog
          id={editor.id}
          hasKey={(byId.get(editor.id)?.credentialCount ?? 0) > 0}
          onClose={() => setEditor(null)}
        />
      ) : null}
      {editor?.type === "delete" ? (
        <ConfirmDialog
          title={t("dialogs.confirmDeleteProvider", { providerId: editor.id })}
          description={t("dialogs.confirmDeleteProviderDescription")}
          confirm={t("actions.confirmDelete")}
          destructive
          onConfirm={() => remove(editor.id)}
          onClose={() => setEditor(null)}
        />
      ) : null}
    </WayDialog>
  )
}

function Group({
  title,
  hint,
  actions,
  empty,
  children,
}: {
  title: string
  hint?: string
  actions: ReactNode
  empty: string
  children: ReactNode[]
}) {
  return (
    <section className="grid gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{title}</h3>
        <div className="flex items-center gap-1.5">{actions}</div>
      </div>
      {hint ? (
        <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
      ) : null}
      {children.length > 0 ? (
        <ul className="divide-y rounded-lg border">{children}</ul>
      ) : (
        <p className="text-xs leading-5 text-muted-foreground">{empty}</p>
      )}
    </section>
  )
}

function Row({
  name,
  detail,
  busy,
  children,
}: {
  name: string
  detail: ReactNode
  busy: boolean
  children: ReactNode
}) {
  return (
    <li className="flex flex-wrap items-center gap-x-3 gap-y-1.5 px-3 py-2">
      <div className="min-w-36 flex-1">
        <div className="flex items-center gap-2 text-sm">
          <span className="truncate">{name}</span>
          {busy ? (
            <Loader2
              className="size-3 shrink-0 animate-spin text-muted-foreground"
              aria-hidden="true"
            />
          ) : null}
        </div>
        <div className="flex flex-wrap gap-x-2 text-xs text-muted-foreground">
          {detail}
        </div>
      </div>
      <div className="flex items-center gap-1.5">{children}</div>
    </li>
  )
}

function Connection({ provider }: { provider: OpenCodeConnectedProvider }) {
  const t = useTranslations("AcpAgentSettings")
  const { connection, envName, credentialCount, statusMessage } = provider
  return (
    <>
      <span>
        {connection === "oauth"
          ? t("openCode.authKindOauth")
          : connection === "env"
            ? t("openCode.authKindEnv", { name: envName ?? "" })
            : connection === "none"
              ? t("openCode.authKindNone")
              : t("openCode.authKindApi")}
      </span>
      {provider.inCatalog ? null : (
        <Badge variant="secondary" className="text-3xs">
          {t("openCode.customBadge")}
        </Badge>
      )}
      {statusMessage ? (
        <span className="text-amber-600 dark:text-amber-400">
          {statusMessage}
        </span>
      ) : null}
      {credentialCount === 0 && envName ? (
        <span>{t("openCode.envConnectionHint", { name: envName })}</span>
      ) : null}
    </>
  )
}

/** The user's own provider: its block in the config file. */
function BlockDialog({
  id,
  hasKey,
  onClose,
}: WayProps & { id: string; hasKey: boolean }) {
  const t = useTranslations("AcpAgentSettings")
  const ime = useImeGuard()
  const file = useOpenCodeConfig()
  const [block] = useState(
    () => extractOpenCodeConfigValues(file.text).providers[id]
  )
  const [form, setForm] = useState(() => openCodeBlockDraft(block))
  const [typed, setTyped] = useState("")
  const set = (patch: Partial<typeof form>) => setForm({ ...form, ...patch })
  const setModel = (index: number, patch: Partial<OpenCodeModelDraft>) =>
    set({
      models: form.models.map((model, at) =>
        at === index ? { ...model, ...patch } : model
      ),
    })
  const addModel = () => {
    const modelId = typed.trim()
    if (!modelId) return
    setTyped("")
    if (form.models.some((model) => model.id.trim() === modelId)) return
    set({
      models: [...form.models, { from: null, id: modelId, name: modelId }],
    })
  }

  const native = block.shape === "native"
  const doubled = doubledModel(form.models)
  const protocol = openCodeModelsProtocol(form.npm)
  return (
    <WayDialog
      title={id}
      description={t("openCode.customProviderConfigHint")}
      form={{ ...form, typed }}
      problem={doubled ? t("errors.modelExists", { modelId: doubled }) : null}
      onSave={() => file.change((next) => applyOpenCodeBlock(next, id, form))}
      onClose={onClose}
    >
      <WayText
        label={t("openCode.connect.displayName")}
        value={form.name}
        onChange={(name) => set({ name })}
        placeholder="My Provider"
      />
      <WaySelect
        label={t("openCode.connect.package")}
        variable={native ? "package" : "npm"}
        value={form.npm.trim() || OPENCODE_PROVIDER_NPM_OPTIONS[0].value}
        options={buildOpenCodeNpmOptions(form.npm).map((npm) => ({
          value: npm,
          label: npm,
        }))}
        onChange={(npm) => set({ npm })}
      />
      <WayText
        label={t("ways.address")}
        variable={native ? "settings.baseURL" : "options.baseURL"}
        value={form.baseUrl}
        onChange={(baseUrl) => set({ baseUrl })}
        placeholder="https://api.example.com/v1"
      />
      <WayField
        label={t("openCode.modelManagement")}
        hint={t("openCode.modelDescription")}
      >
        {(fieldId) => (
          <div className="grid gap-1.5">
            {form.models.map((model, index) => (
              <div
                key={model.from ?? `new-${index}`}
                className="flex items-center gap-1.5"
              >
                <Input
                  value={model.id}
                  aria-label={t("openCode.modelId")}
                  placeholder={t("openCode.modelId")}
                  spellCheck={false}
                  onChange={(event) =>
                    setModel(index, { id: event.target.value })
                  }
                />
                <Input
                  value={model.name}
                  aria-label={t("openCode.modelName")}
                  placeholder={t("openCode.modelName")}
                  onChange={(event) =>
                    setModel(index, { name: event.target.value })
                  }
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  title={t("openCode.deleteModel", { modelId: model.id })}
                  aria-label={t("openCode.deleteModel", { modelId: model.id })}
                  onClick={() =>
                    set({ models: form.models.filter((_, at) => at !== index) })
                  }
                >
                  <X className="size-3.5" aria-hidden="true" />
                </Button>
              </div>
            ))}
            <div className="flex flex-wrap items-center gap-1.5">
              <Input
                id={fieldId}
                className="min-w-40 flex-1"
                value={typed}
                placeholder={t("openCode.modelId")}
                spellCheck={false}
                onChange={(event) => setTyped(event.target.value)}
                {...ime.props}
                onKeyDown={(event) => {
                  if (ime.isComposing(event) || event.key !== "Enter") return
                  event.preventDefault()
                  addModel()
                }}
              />
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={!typed.trim()}
                onClick={addModel}
              >
                <Plus className="size-3.5" aria-hidden="true" />
                {t("openCode.addModel")}
              </Button>
              {protocol ? (
                <ProviderModelsPicker
                  input={{
                    protocol,
                    baseUrl: form.baseUrl,
                    // OpenCode keeps it; it is read there to ask.
                    storedKey: hasKey
                      ? { kind: "opencodeCredential", integrationId: id }
                      : null,
                  }}
                  configured={form.models.map((model) => model.id)}
                  onConfirm={(ids) =>
                    set({ models: withPickedModels(form.models, ids) })
                  }
                />
              ) : null}
            </div>
          </div>
        )}
      </WayField>
    </WayDialog>
  )
}
