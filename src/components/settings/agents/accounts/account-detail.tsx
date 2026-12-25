"use client"

import { useEffect, useId, useState } from "react"
import { useTranslations } from "next-intl"
import { Info, Loader2, Trash2, Wrench } from "lucide-react"

import {
  SettingCard,
  SettingNote,
  SettingRow,
} from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import type { InstanceSummary } from "@/lib/agent-contract"
import {
  getAgentInstanceEnv,
  type UpdateAgentInstanceInput,
} from "@/lib/api/agent-instances"
import { toErrorMessage } from "@/lib/app-error"

import { AccountColorPicker } from "./account-color"
import {
  MAX_ACCOUNT_NAME_CHARS,
  formatEnv,
  hasOwnSignIn,
  hasSharedFolder,
  parseEnvLines,
  type AccountListItem,
} from "./account-model"

/** Saves a change to an account; resolves to the account as saved, `null`
 *  if it failed (the section has said why). */
export type UpdateAccount = (
  patch: UpdateAgentInstanceInput
) => Promise<InstanceSummary | null>

export interface AccountDetailProps {
  item: AccountListItem
  /** The agent's name. */
  agent: string
  /** A request for this account is under way. */
  busy: boolean
  onUpdate: UpdateAccount
  onSignIn: () => void
  onRepair: () => void
  onDelete: () => void
}

/**
 * One account's details. Every change applies at once — there is no page
 * draft: name and colour together, the variables on their own, the switches
 * as they're flipped. The default account is the agent's own: only whether
 * it's a backup is set here, the rest is the agent's settings on this page.
 */
export function AccountDetail(props: AccountDetailProps) {
  return props.item.isDefault ? (
    <DefaultAccountDetail {...props} />
  ) : (
    <AddedAccountDetail {...props} />
  )
}

function DefaultAccountDetail({
  item,
  agent,
  busy,
  onUpdate,
  onSignIn,
}: AccountDetailProps) {
  const t = useTranslations("AgentAccounts")
  return (
    <div className="space-y-3 p-3">
      <SettingNote icon={Info}>
        {t("detail.defaultNote", { agent })}
      </SettingNote>
      <SettingCard>
        <BackupRow item={item} busy={busy} onUpdate={onUpdate} />
      </SettingCard>
      <div className="flex flex-wrap gap-2">
        <SignInButton item={item} busy={busy} onSignIn={onSignIn} />
      </div>
    </div>
  )
}

function AddedAccountDetail({
  item,
  busy,
  onUpdate,
  onSignIn,
  onRepair,
  onDelete,
}: AccountDetailProps) {
  const t = useTranslations("AgentAccounts")
  const nameId = useId()
  const colorLabelId = useId()
  const enabledId = useId()
  const envId = useId()

  const [name, setName] = useState(item.instance.name)
  const [color, setColor] = useState<string | null>(item.color)
  // The variables as saved; `null` until read. The editor stays shut until
  // then: saving replaces them all, so an editor that started empty would
  // drop them.
  const [envBaseline, setEnvBaseline] = useState<string | null>(null)
  const [envText, setEnvText] = useState("")
  const [envError, setEnvError] = useState<string | null>(null)

  // Remounted for each account, so one read per account opened; a reply for
  // an account no longer shown is dropped.
  useEffect(() => {
    let live = true
    getAgentInstanceEnv(item.id).then(
      (saved) => {
        if (!live) return
        const text = formatEnv(saved)
        setEnvBaseline(text)
        setEnvText(text)
      },
      (error: unknown) => {
        if (live) setEnvError(toErrorMessage(error))
      }
    )
    return () => {
      live = false
    }
  }, [item.id])

  const trimmedName = name.trim()
  const identityChanged =
    trimmedName !== item.instance.name || color !== item.color
  const env = parseEnvLines(envText)

  const saveIdentity = () => {
    const patch: UpdateAgentInstanceInput = {}
    if (trimmedName !== item.instance.name) patch.name = trimmedName
    if (color !== item.color) patch.color = color
    void onUpdate(patch).then((saved) => {
      if (!saved) return
      setName(saved.name)
      setColor(saved.color ?? null)
    })
  }

  const saveEnv = () => {
    const next = env.env
    void onUpdate({ env: next }).then((saved) => {
      if (!saved) return
      const text = formatEnv(next)
      setEnvBaseline(text)
      setEnvText(text)
    })
  }

  return (
    <div className="space-y-3 p-3">
      <SettingCard>
        <SettingRow htmlFor={nameId} title={t("fields.name")}>
          <Input
            id={nameId}
            value={name}
            maxLength={MAX_ACCOUNT_NAME_CHARS}
            disabled={busy}
            onChange={(event) => setName(event.target.value)}
          />
        </SettingRow>
        <SettingRow title={<span id={colorLabelId}>{t("fields.color")}</span>}>
          <AccountColorPicker
            value={color}
            onChange={setColor}
            disabled={busy}
            labelledBy={colorLabelId}
          />
        </SettingRow>
        <div className="flex items-center justify-end gap-2 p-3">
          {busy ? (
            <Loader2
              aria-hidden
              className="size-3.5 animate-spin text-muted-foreground"
            />
          ) : null}
          <Button
            type="button"
            size="sm"
            disabled={busy || !identityChanged || trimmedName === ""}
            onClick={saveIdentity}
          >
            {t("actions.save")}
          </Button>
        </div>
      </SettingCard>

      <SettingCard>
        <SettingRow
          htmlFor={enabledId}
          title={t("fields.enabled")}
          description={t("fields.enabledHint")}
          control={
            <Switch
              id={enabledId}
              checked={item.enabled}
              disabled={busy}
              onCheckedChange={(on) => void onUpdate({ enabled: on })}
            />
          }
        />
        <BackupRow item={item} busy={busy} onUpdate={onUpdate} />
      </SettingCard>

      <SettingCard>
        <SettingRow
          htmlFor={envId}
          title={t("fields.env")}
          description={t("fields.envHint")}
        >
          <Textarea
            id={envId}
            value={envText}
            disabled={busy || envBaseline === null}
            spellCheck={false}
            placeholder={
              envBaseline === null && !envError
                ? t("fields.envLoading")
                : "KEY=VALUE"
            }
            aria-invalid={env.badLines.length > 0 || undefined}
            className="min-h-24 font-mono text-xs"
            onChange={(event) => setEnvText(event.target.value)}
          />
          {envError ? (
            <p role="alert" className="text-xs break-words text-destructive">
              {t("fields.envLoadFailed", { error: envError })}
            </p>
          ) : null}
          {env.badLines.length > 0 ? (
            <p role="alert" className="text-xs text-destructive">
              {t("fields.envBadLines", { lines: env.badLines.join(", ") })}
            </p>
          ) : null}
          <div className="flex justify-end">
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={
                busy ||
                envBaseline === null ||
                envText === envBaseline ||
                env.badLines.length > 0
              }
              onClick={saveEnv}
            >
              {t("actions.saveEnv")}
            </Button>
          </div>
        </SettingRow>
      </SettingCard>

      <div className="flex flex-wrap items-center gap-2">
        {hasOwnSignIn(item.mode) ? (
          <SignInButton item={item} busy={busy} onSignIn={onSignIn} />
        ) : null}
        {hasSharedFolder(item.mode) ? (
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={onRepair}
          >
            <Wrench aria-hidden />
            {t("actions.repair")}
          </Button>
        ) : null}
        <Button
          type="button"
          size="sm"
          variant="destructive"
          className="ms-auto"
          disabled={busy}
          onClick={onDelete}
        >
          <Trash2 aria-hidden />
          {t("actions.delete")}
        </Button>
      </div>
    </div>
  )
}

function BackupRow({
  item,
  busy,
  onUpdate,
}: Pick<AccountDetailProps, "item" | "busy" | "onUpdate">) {
  const t = useTranslations("AgentAccounts")
  const id = useId()
  return (
    <SettingRow
      htmlFor={id}
      title={t("fields.backup")}
      description={t("fields.backupHint")}
      control={
        <Switch
          id={id}
          checked={item.useAsBackup}
          disabled={busy}
          onCheckedChange={(on) => void onUpdate({ useAsBackup: on })}
        />
      }
    />
  )
}

/** "Sign in" while the account isn't signed in, "Sign in again" once it
 *  is: the CLI's own login under this account's folder. */
function SignInButton({
  item,
  busy,
  onSignIn,
}: Pick<AccountDetailProps, "item" | "busy" | "onSignIn">) {
  const t = useTranslations("AgentAccounts")
  return (
    <Button
      type="button"
      size="sm"
      variant={item.offersSignIn ? "default" : "outline"}
      disabled={busy || !item.enabled}
      onClick={onSignIn}
    >
      {item.status === "signed_in"
        ? t("actions.signInAgain")
        : t("actions.signIn")}
    </Button>
  )
}
