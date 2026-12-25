"use client"

import { useId, useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Textarea } from "@/components/ui/textarea"
import {
  formatAgentInstanceId,
  type AccountMode,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import type { CreateAgentInstanceInput } from "@/lib/api/agent-instances"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"

import { AccountColorPicker, freeAccountColor } from "./account-color"
import {
  accountModeHint,
  accountModeLabel,
  slugIssueLabel,
} from "./account-labels"
import {
  MAX_ACCOUNT_NAME_CHARS,
  defaultAccountMode,
  parseEnvLines,
  shareTargets,
  slugFromName,
  slugIssue,
  type AccountListItem,
  type SlugIssue,
} from "./account-model"

export interface AddAccountDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  kind: AgentType
  /** The agent's name. */
  agent: string
  /** How this kind can add an account (`getAgentAccountModes`), in order. */
  modes: readonly AccountMode[]
  /** The kind's live accounts: what a new one can share with. */
  accounts: readonly AccountListItem[]
  /** Every id the kind has had, deleted accounts' included: never reused. */
  usedIds: ReadonlySet<AgentInstanceId>
  /**
   * Adds the account, then signs it in when `signIn`; rejects with why it
   * couldn't (the dialog shows it and stays open).
   */
  onCreate: (input: CreateAgentInstanceInput, signIn: boolean) => Promise<void>
}

/**
 * Adding an account: its name and colour, its id, how it keeps its sign-in
 * and history (the choices are the kind's, DESIGN §5/§5A), what it shares
 * with or which folder it uses, and its variables; then "Save and sign in".
 * The folder is sent as typed — the backend resolves it, never the UI.
 */
export function AddAccountDialog(props: AddAccountDialogProps) {
  const t = useTranslations("AgentAccounts")
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle>{t("add.title", { agent: props.agent })}</DialogTitle>
          <DialogDescription>{t("add.description")}</DialogDescription>
        </DialogHeader>
        {/* Mounted only while the dialog is open: every opening starts on
            an empty form. */}
        <AddAccountForm {...props} />
      </DialogContent>
    </Dialog>
  )
}

function AddAccountForm({
  onOpenChange,
  kind,
  agent,
  modes,
  accounts,
  usedIds,
  onCreate,
}: AddAccountDialogProps) {
  const t = useTranslations("AgentAccounts")
  const formId = useId()
  const nameId = `${formId}-name`
  const slugId = `${formId}-slug`
  const colorLabelId = `${formId}-color`
  const modeLabelId = `${formId}-mode`
  const targetId = `${formId}-target`
  const folderId = `${formId}-folder`
  const envId = `${formId}-env`

  const [name, setName] = useState("")
  const [typedSlug, setTypedSlug] = useState<string | null>(null)
  const [color, setColor] = useState<string | null>(() =>
    freeAccountColor(accounts.map((account) => account.color))
  )
  const [mode, setMode] = useState<AccountMode | null>(() =>
    defaultAccountMode(modes)
  )
  // The default account (its id is the kind's) until another is chosen.
  const [target, setTarget] = useState<AgentInstanceId>(kind)
  const [folder, setFolder] = useState("")
  const [envText, setEnvText] = useState("")
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // The slug follows the name until the user types one of their own.
  const slug = typedSlug ?? slugFromName(name)
  const issue = slugIssue(kind, slug, usedIds)
  const env = parseEnvLines(envText)
  const sharing = mode === "share_history" || mode === "preset"
  const targets = sharing && mode ? shareTargets(mode, accounts) : []
  // A choice the other mode doesn't allow falls back to the first allowed.
  const shareWith = targets.some((item) => item.id === target)
    ? target
    : (targets[0]?.id ?? null)
  const valid =
    name.trim() !== "" &&
    mode !== null &&
    issue === null &&
    (!sharing || shareWith !== null) &&
    env.badLines.length === 0
  // A preset uses another account's sign-in: there is nothing to sign in.
  const signsIn = mode !== "preset"

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!valid || submitting || mode === null) return
    const input: CreateAgentInstanceInput = {
      kind,
      slug,
      name: name.trim(),
      color,
      accountMode: mode,
    }
    if (sharing) input.shareWith = shareWith
    // Sent as typed; left out, Codeg makes the folder.
    const typedFolder = mode === "separate_folder" && folder.trim() !== ""
    if (typedFolder) input.homeDir = folder
    if (Object.keys(env.env).length > 0) input.env = env.env
    setSubmitting(true)
    setError(null)
    onCreate(input, signsIn).then(
      () => setSubmitting(false),
      (failure: unknown) => {
        setSubmitting(false)
        setError(toErrorMessage(failure))
      }
    )
  }

  return (
    <form onSubmit={submit} className="grid min-w-0 gap-4" noValidate>
      <div className="grid gap-1.5">
        <Label htmlFor={nameId}>{t("fields.name")}</Label>
        <Input
          id={nameId}
          value={name}
          maxLength={MAX_ACCOUNT_NAME_CHARS}
          placeholder={t("add.namePlaceholder")}
          autoFocus
          onChange={(event) => setName(event.target.value)}
        />
      </div>

      <div className="grid gap-1.5">
        <Label htmlFor={slugId}>{t("fields.slug")}</Label>
        <Input
          id={slugId}
          value={slug}
          spellCheck={false}
          autoCapitalize="off"
          aria-invalid={(issue !== null && slug !== "") || undefined}
          aria-describedby={`${slugId}-hint`}
          className="font-mono"
          onChange={(event) => setTypedSlug(event.target.value)}
        />
        <SlugHint
          id={`${slugId}-hint`}
          // An empty id only matters once there is a name it didn't follow.
          issue={name.trim() === "" && issue === "empty" ? null : issue}
          instance={formatAgentInstanceId(kind, slug || "…")}
        />
      </div>

      <div className="grid gap-1.5">
        <Label id={colorLabelId}>{t("fields.color")}</Label>
        <AccountColorPicker
          value={color}
          onChange={setColor}
          labelledBy={colorLabelId}
        />
      </div>

      <div className="grid gap-1.5">
        <Label id={modeLabelId}>{t("add.mode")}</Label>
        <RadioGroup
          value={mode ?? ""}
          onValueChange={(value) => setMode(value as AccountMode)}
          aria-labelledby={modeLabelId}
          className="gap-2"
        >
          {modes.map((option) => (
            <Label
              key={option}
              htmlFor={`${formId}-mode-${option}`}
              className="flex cursor-pointer items-start gap-3 rounded-lg border p-3 font-normal has-[[data-state=checked]]:border-primary/60"
            >
              <RadioGroupItem
                id={`${formId}-mode-${option}`}
                value={option}
                className="mt-0.5"
              />
              <span className="grid gap-0.5">
                <span className="text-sm font-medium">
                  {accountModeLabel(t, option)}
                </span>
                <span className="text-xs leading-5 text-muted-foreground">
                  {accountModeHint(t, option, agent)}
                </span>
              </span>
            </Label>
          ))}
        </RadioGroup>
      </div>

      {sharing ? (
        <div className="grid gap-1.5">
          <Label htmlFor={targetId}>
            {mode === "preset" ? t("add.presetOf") : t("add.shareWith")}
          </Label>
          <Select value={shareWith ?? ""} onValueChange={setTarget}>
            <SelectTrigger id={targetId} className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {targets.map((item) => (
                <SelectItem key={item.id} value={item.id}>
                  {item.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ) : null}

      {mode === "separate_folder" ? (
        <div className="grid gap-1.5">
          <Label htmlFor={folderId}>{t("add.folder")}</Label>
          <Input
            id={folderId}
            value={folder}
            spellCheck={false}
            autoCapitalize="off"
            placeholder={t("add.folderPlaceholder")}
            aria-describedby={`${folderId}-hint`}
            className="font-mono"
            onChange={(event) => setFolder(event.target.value)}
          />
          <p id={`${folderId}-hint`} className="text-xs text-muted-foreground">
            {t("add.folderHint")}
          </p>
        </div>
      ) : null}

      <div className="grid gap-1.5">
        <Label htmlFor={envId}>{t("fields.env")}</Label>
        <Textarea
          id={envId}
          value={envText}
          spellCheck={false}
          placeholder="KEY=VALUE"
          aria-invalid={env.badLines.length > 0 || undefined}
          className="min-h-20 font-mono text-xs"
          onChange={(event) => setEnvText(event.target.value)}
        />
        {env.badLines.length > 0 ? (
          <p role="alert" className="text-xs text-destructive">
            {t("fields.envBadLines", { lines: env.badLines.join(", ") })}
          </p>
        ) : (
          <p className="text-xs text-muted-foreground">
            {t("add.envHint", { agent })}
          </p>
        )}
      </div>

      {error ? (
        <p role="alert" className="text-sm break-words text-destructive">
          {error}
        </p>
      ) : null}

      <DialogFooter>
        <Button
          type="button"
          variant="outline"
          disabled={submitting}
          onClick={() => onOpenChange(false)}
        >
          {t("actions.cancel")}
        </Button>
        <Button type="submit" disabled={!valid || submitting}>
          {submitting ? (
            <Loader2 aria-hidden className="size-4 animate-spin" />
          ) : null}
          {signsIn ? t("add.saveAndSignIn") : t("add.save")}
        </Button>
      </DialogFooter>
    </form>
  )
}

function SlugHint({
  id,
  issue,
  instance,
}: {
  id: string
  issue: SlugIssue | null
  instance: AgentInstanceId
}) {
  const t = useTranslations("AgentAccounts")
  if (issue === null) {
    return (
      <p id={id} className="text-xs text-muted-foreground">
        {t("add.slugHint", { id: instance })}
      </p>
    )
  }
  return (
    <p id={id} role="alert" className="text-xs text-destructive">
      {slugIssueLabel(t, issue)}
    </p>
  )
}
