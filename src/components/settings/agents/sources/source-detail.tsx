"use client"

import { useCallback, useEffect, useId, useState, type ReactNode } from "react"
import {
  ChevronRight,
  Loader2,
  Power,
  Terminal,
  Trash2,
  Wrench,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { SourceColorPicker } from "@/components/agents/source-picker"
import { SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { WindowBar } from "@/components/usage-limits/usage-limit-card"
import type {
  AuthState,
  FoundIn,
  KeyForm,
  KindSources,
  SourceSummary,
} from "@/lib/agent-contract"
import { getSourceEnv, type SourcePatch } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import {
  accountWindows,
  hasSignIn,
  isVendorKey,
  sourceLabel,
} from "@/lib/source-label"
import { orderWindows } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

import { formatEnv, parseEnvLines } from "./env-lines"
import { KeyFields, filledIn } from "./key-fields"
import { ProviderRows } from "./provider-rows"
import { SourceModelField } from "./source-model-field"
import { mainModelOf } from "./source-models"
import { canBeProvider, type SourceItem } from "./source-view"
import type { OtherWay } from "./sources-parts"

/** The longest name a source can have, as the backend counts it. */
const MAX_NAME_CHARS = 64

export interface SourceDetailProps {
  item: SourceItem
  current: KindSources
  agent: string
  /** Whether it is signed in, once that is known. */
  auth: AuthState | undefined
  /** A request for it is under way. */
  busy: boolean
  /** Resolves to whether it was saved and read again; why not is said
   *  elsewhere. */
  onUpdate: (patch: SourcePatch) => Promise<boolean>
  onSignIn: () => void
  onSignOut: () => void
  onRecheck: () => void
  onRepair: () => void
  onRemove: () => void
  onSaveAsProvider: () => void
  onUseInTerminal: () => void
  /** The agent's own ways to connect it, which set up its own settings. */
  others: readonly OtherWay[]
  /** Where the models of the agent's own settings are. */
  onOpenOwnModels?: () => void
}

/**
 * Everything about one source, as rows of the card it is in. What is picked
 * applies at once; what is typed has a save of its own. What a source has
 * depends on what it runs on.
 */
export function SourceDetail(props: SourceDetailProps) {
  const { item, current, agent, busy, onUpdate, onOpenOwnModels, others } =
    props
  const t = useTranslations("SourceSettings.detail")
  const colorId = useId()
  const { source } = item
  const { kind } = current
  const isOwn = source.source_type === "own"
  const vendorKey = isVendorKey(source) ? current.add.key : undefined
  return (
    <div className="divide-y divide-border/60">
      {isOwn ? (
        <p className="p-3 text-xs leading-5 text-muted-foreground">
          {t("ownNote")}
        </p>
      ) : null}
      <NameRow source={source} agent={agent} busy={busy} onUpdate={onUpdate} />
      <SettingRow
        title={<span id={colorId}>{t("color")}</span>}
        control={
          <div data-field>
            <SourceColorPicker
              value={source.color ?? null}
              onChange={(color) => void onUpdate({ color })}
              disabled={busy}
              labelledBy={colorId}
            />
          </div>
        }
      />
      {isOwn ? <FoundInRow foundIn={source.found_in} /> : null}
      {hasSignIn(source) ? <SignInRow {...props} /> : null}
      <QuotaRow item={item} />

      {source.provider ? (
        <ProviderRows
          kind={kind}
          source={source}
          provider={source.provider}
          status={item.status}
          busy={busy}
          onUpdate={onUpdate}
        />
      ) : null}
      {vendorKey ? (
        <VendorKeyRow
          source={source}
          form={vendorKey}
          busy={busy}
          onUpdate={onUpdate}
        />
      ) : null}

      <ModelRow
        title={t("defaultModel")}
        kind={kind}
        source={source}
        value={source.default_model ?? null}
        noneLabel={
          mainModelOf(kind, source.provider?.model) ?? t("followAgent")
        }
        busy={busy}
        onChange={(defaultModel) => void onUpdate({ defaultModel })}
      />
      {current.sources.length > 1 ? (
        <ModelRow
          title={t("fallbackModel")}
          hint={t("fallbackModelHint")}
          kind={kind}
          source={source}
          value={source.fallback_model ?? null}
          noneLabel={t("noFallback")}
          busy={busy}
          onChange={(fallbackModel) => void onUpdate({ fallbackModel })}
        />
      ) : null}
      {isOwn && onOpenOwnModels ? (
        <SettingRow
          title={t("modelTable")}
          description={t("ownModelsHint", { agent })}
          control={
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={onOpenOwnModels}
            >
              {t("edit")}
            </Button>
          }
        />
      ) : null}
      {isOwn && others.length > 0 ? (
        <SettingRow
          title={t("otherWays")}
          description={t("otherWaysHint", { agent })}
        >
          <div className="flex flex-wrap gap-2">
            {others.map((other) => (
              <Button
                key={other.id}
                type="button"
                size="sm"
                variant="outline"
                title={other.hint}
                onClick={other.open}
              >
                {other.label}
              </Button>
            ))}
          </div>
        </SettingRow>
      ) : null}

      {source.source_type === "login" && !vendorKey ? (
        <Advanced source={source} busy={busy} onUpdate={onUpdate} />
      ) : null}
      <Actions {...props} />
    </div>
  )
}

type RowProps = Pick<SourceDetailProps, "busy" | "onUpdate"> & {
  source: SourceSummary
}

function NameRow({
  source,
  agent,
  busy,
  onUpdate,
}: RowProps & { agent: string }) {
  const t = useTranslations("SourceSettings.detail")
  const tLabel = useTranslations("Sources.label")
  const id = useId()
  // `null`: as saved.
  const [typed, setTyped] = useState<string | null>(null)
  const saved = source.name ?? ""
  const name = typed ?? saved
  const changed = name.trim() !== saved
  const save = () => {
    if (busy || !changed) return
    void onUpdate({ name: name.trim() }).then((done) => {
      if (done) setTyped(null)
    })
  }
  return (
    <SettingRow
      htmlFor={id}
      title={t("name")}
      control={
        <div data-field className="flex w-60 items-center gap-2">
          <Input
            id={id}
            value={name}
            maxLength={MAX_NAME_CHARS}
            // Without a name of its own it is called by what it is.
            placeholder={sourceLabel(
              { ...source, name: undefined },
              agent,
              tLabel
            )}
            disabled={busy}
            className="h-8 min-w-0 flex-1 bg-background"
            onChange={(event) => setTyped(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.nativeEvent.isComposing) return
              event.preventDefault()
              save()
            }}
          />
          {changed ? (
            <Button type="button" size="sm" disabled={busy} onClick={save}>
              {t("save")}
            </Button>
          ) : null}
        </div>
      }
    />
  )
}

function FoundInRow({ foundIn }: { foundIn: FoundIn | undefined }) {
  const t = useTranslations("SourceSettings.detail")
  if (!foundIn || foundIn.type === "unknown") return null
  return (
    <SettingRow
      title={t("foundIn")}
      description={
        <>
          {foundIn.type === "variable" ? `${t("variable")} ` : null}
          <span className="font-mono break-all">
            {foundIn.type === "file" ? foundIn.path : foundIn.name}
          </span>
        </>
      }
    />
  )
}

function SignInRow({
  item,
  auth,
  busy,
  onSignIn,
  onSignOut,
  onRecheck,
}: SourceDetailProps) {
  const t = useTranslations("SourceSettings.detail")
  const { source } = item
  const signedIn = auth === "signed_in"
  const disabled = busy || source.enabled !== true
  let state: string
  if (signedIn) {
    state = source.account
      ? t("signedInAs", { account: source.account })
      : t("signedIn")
  } else if (auth === "signed_out") {
    state = t("signedOut")
  } else {
    state = auth === "unknown" ? t("signInUnknown") : t("signInChecking")
  }
  return (
    <SettingRow
      title={t("signInTitle")}
      description={state}
      control={
        <div className="flex flex-wrap justify-end gap-2">
          {auth === "unknown" ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={disabled}
              onClick={onRecheck}
            >
              {t("recheck")}
            </Button>
          ) : null}
          {/* One in the agent's own folder is the terminal's login too. */}
          {signedIn &&
          (source.account_mode === "separate_folder" ||
            source.account_mode === "share_history") ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={onSignOut}
            >
              {t("signOut")}
            </Button>
          ) : null}
          <Button
            type="button"
            size="sm"
            variant={auth === "signed_out" ? "default" : "outline"}
            disabled={disabled}
            onClick={onSignIn}
          >
            {auth === "signed_out" ? t("signIn") : t("signInAgain")}
          </Button>
        </div>
      }
    />
  )
}

function QuotaRow({ item }: { item: SourceItem }) {
  const t = useTranslations("SourceSettings.detail")
  const now = useNow(60_000)
  const windows = orderWindows(accountWindows(item.report))
  if (windows.length === 0) return null
  return (
    <SettingRow title={t("quota")}>
      <div className="space-y-3">
        {windows.map((window) => (
          <WindowBar key={window.id} window={window} readout="left" now={now} />
        ))}
      </div>
    </SettingRow>
  )
}

function ModelRow({
  title,
  hint,
  kind,
  source,
  value,
  noneLabel,
  busy,
  onChange,
}: {
  title: string
  hint?: string
  kind: KindSources["kind"]
  source: SourceSummary
  value: string | null
  noneLabel: string
  busy: boolean
  onChange: (model: string | null) => void
}) {
  const id = useId()
  return (
    <SettingRow
      htmlFor={id}
      title={title}
      description={hint}
      descriptionBelow
      control={
        <SourceModelField
          id={id}
          kind={kind}
          source={source.id}
          value={value}
          noneLabel={noneLabel}
          disabled={busy}
          onChange={onChange}
        />
      }
    />
  )
}

/** A source's variables, the credentials among them masked; read when it is
 *  mounted and after each save. `null` until then: saving replaces them all,
 *  so nothing may be saved before. */
function useSourceEnv(id: SourceSummary["id"]) {
  const [env, setEnv] = useState<Record<string, string> | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reads, setReads] = useState(0)
  useEffect(() => {
    let live = true
    getSourceEnv(id).then(
      (saved) => {
        if (!live) return
        setEnv(saved)
        setError(null)
      },
      (failure: unknown) => {
        if (live) setError(toErrorMessage(failure))
      }
    )
    return () => {
      live = false
    }
  }, [id, reads])
  return { env, error, reload: useCallback(() => setReads((n) => n + 1), []) }
}

/** The key of the agent's vendor, with what goes with it. */
function VendorKeyRow({
  source,
  form,
  busy,
  onUpdate,
}: RowProps & { form: KeyForm }) {
  const t = useTranslations("SourceSettings.detail")
  const { env, error, reload } = useSourceEnv(source.id)
  // What was typed; the rest is as saved.
  const [typed, setTyped] = useState<Record<string, string>>({})
  const saved = env ?? {}
  const extra = Object.fromEntries(
    (form.extra ?? []).map((name) => [name, saved[name] ?? ""])
  )
  const values = { ...extra, ...typed }
  const next = filledIn({
    ...saved,
    ...values,
    [form.env]: values[form.env]?.trim() || (saved[form.env] ?? ""),
  })
  const changed = env !== null && formatEnv(next) !== formatEnv(filledIn(saved))
  const save = () =>
    void onUpdate({ env: next }).then((done) => {
      if (!done) return
      setTyped({})
      reload()
    })
  return (
    <div className="space-y-3 p-3">
      <KeyFields
        form={form}
        values={values}
        storedKey={saved[form.env]}
        disabled={busy || env === null}
        onChange={setTyped}
      />
      {error ? <LoadError>{t("envLoadFailed", { error })}</LoadError> : null}
      {changed ? (
        <div className="flex justify-end">
          <Button type="button" size="sm" disabled={busy} onClick={save}>
            {t("save")}
          </Button>
        </div>
      ) : null}
    </div>
  )
}

function LoadError({ children }: { children: string }) {
  return (
    <p role="alert" className="text-xs break-words text-destructive">
      {children}
    </p>
  )
}

/** What few need of a login: its folder, its variables, its id. */
function Advanced({ source, busy, onUpdate }: RowProps) {
  const t = useTranslations("SourceSettings.detail")
  return (
    <Collapsible>
      <CollapsibleTrigger className="group flex w-full cursor-pointer items-center gap-1.5 p-3 text-sm font-medium outline-none hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset">
        {t("advanced")}
        <ChevronRight
          aria-hidden
          className="ms-auto size-4 text-muted-foreground transition-transform group-data-[state=open]:rotate-90 rtl:rotate-180 rtl:group-data-[state=open]:rotate-90"
        />
      </CollapsibleTrigger>
      <CollapsibleContent className="divide-y divide-border/60 border-t border-border/60">
        {source.home_dir ? (
          <SettingRow
            title={t("folder")}
            description={<Mono>{source.home_dir}</Mono>}
          />
        ) : null}
        <SettingRow title={t("id")} description={<Mono>{source.id}</Mono>} />
        <EnvRow source={source} busy={busy} onUpdate={onUpdate} />
      </CollapsibleContent>
    </Collapsible>
  )
}

function Mono({ children }: { children: ReactNode }) {
  return <span className="font-mono break-all select-text">{children}</span>
}

function EnvRow({ source, busy, onUpdate }: RowProps) {
  const t = useTranslations("SourceSettings.detail")
  const id = useId()
  const { env, error, reload } = useSourceEnv(source.id)
  // `null`: as saved.
  const [typed, setTyped] = useState<string | null>(null)
  const saved = env ? formatEnv(env) : ""
  const text = typed ?? saved
  const lines = parseEnvLines(text)
  const save = () =>
    void onUpdate({ env: lines.env }).then((done) => {
      if (!done) return
      setTyped(null)
      reload()
    })
  return (
    <SettingRow htmlFor={id} title={t("env")} description={t("envHint")}>
      <Textarea
        id={id}
        value={text}
        disabled={busy || env === null}
        spellCheck={false}
        placeholder={env === null && !error ? t("envLoading") : "NAME=value"}
        aria-invalid={lines.badLines.length > 0 || undefined}
        className="min-h-20 font-mono text-xs"
        onChange={(event) => setTyped(event.target.value)}
      />
      {error ? <LoadError>{t("envLoadFailed", { error })}</LoadError> : null}
      {lines.badLines.length > 0 ? (
        <LoadError>
          {t("envBadLines", { lines: lines.badLines.join(", ") })}
        </LoadError>
      ) : null}
      {text !== saved ? (
        <div className="flex justify-end">
          <Button
            type="button"
            size="sm"
            disabled={busy || lines.badLines.length > 0}
            onClick={save}
          >
            {t("save")}
          </Button>
        </div>
      ) : null}
    </SettingRow>
  )
}

function Actions({
  item,
  current,
  busy,
  onUpdate,
  onRecheck,
  onRepair,
  onRemove,
  onSaveAsProvider,
  onUseInTerminal,
}: SourceDetailProps) {
  const t = useTranslations("SourceSettings.detail")
  const { source } = item
  const on = source.enabled === true
  return (
    <div className="flex flex-wrap items-center gap-2 p-3">
      {/* It may have been put right at the provider. */}
      {item.status.type === "key_refused" ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={onRecheck}
        >
          {t("recheck")}
        </Button>
      ) : null}
      {canBeProvider(current, source) ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={onSaveAsProvider}
        >
          {t("saveAsProvider")}
        </Button>
      ) : null}
      {source.can_use_in_terminal ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={onUseInTerminal}
        >
          <Terminal aria-hidden />
          {t("useInTerminal")}
        </Button>
      ) : null}
      {source.account_mode === "share_history" ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={onRepair}
        >
          <Wrench aria-hidden />
          {t("repair")}
        </Button>
      ) : null}
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={busy}
        onClick={() => void onUpdate({ enabled: !on })}
      >
        <Power aria-hidden />
        {on ? t("turnOff") : t("turnOn")}
      </Button>
      {busy ? (
        <Loader2
          aria-hidden
          className="size-3.5 animate-spin text-muted-foreground"
        />
      ) : null}
      <Button
        type="button"
        size="sm"
        variant="destructive"
        className="ms-auto"
        disabled={busy}
        onClick={onRemove}
      >
        <Trash2 aria-hidden />
        {t("remove")}
      </Button>
    </div>
  )
}
