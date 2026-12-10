"use client"

/**
 * An extension's settings form, generated from its settings schema (plan
 * §8.2 "扩展设置", "设置密钥", "表单写入"). U1 shows it in the settings
 * dialog; the form itself has no dialog frame. The export name and props are
 * final.
 *
 * - Reads `extensions_settings_get`; every write sends back the `target`
 *   (record or link generation) of the view it was made from, untouched, and
 *   adopts the view the write returns (with its new target).
 * - Save replaces all non-secret values at once, after checking types,
 *   `min`/`max` and `required` here; the backend checks again. A save refused
 *   because the settings changed meanwhile (`conflict`, `already_exists`)
 *   re-reads the form and says so.
 * - Secret fields show only "set" / "not set"; a value is typed into a dialog
 *   and goes straight to `extensions_settings_set_secret` (see
 *   `secret-field.tsx`). Nothing here keeps or logs it.
 * - "Settings need repair" (`issues`): shown at the top and under the fields;
 *   saving stays possible, since that is how the settings get repaired. A
 *   field's own issue stops showing once that field is edited (the stored
 *   value it was about is no longer what the form holds); the next answer of
 *   the backend says again what is wrong.
 * - A save or reset that went through says so ("Saved") until the next edit.
 */

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { FailureNote } from "@/components/harness/skills/skill-bits"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import {
  getExtensionSettings,
  resetExtensionSettings,
  saveExtensionSettings,
  setExtensionSettingSecret,
} from "@/lib/extensions/api"
import { extErrorOf, isExtError } from "@/lib/extensions/errors"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  InstanceId,
  SettingKey,
  SettingsIssue,
  SettingsView,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"

import { FieldRow } from "./field-row"
import {
  buildValues,
  editDraft,
  initialDraft,
  keyedRecord,
  ownEntry,
  schemaFields,
  valueText,
  type FieldDraft,
  type FormDraft,
  type FormProblem,
} from "./form-model"
import { useProblemText } from "./problem-text"
import { SecretField } from "./secret-field"

export interface ExtensionSettingsFormProps {
  /** Whose settings (`dev:` for a development link). */
  instance: InstanceId
  /** A save or reset succeeded; `view` is what the backend holds now. */
  onSaved?: (view: SettingsView) => void
  /** The user left without saving. With nothing to save (no fields), the
   *  button that calls it says "Close". */
  onCancel?: () => void
  /** What to say when there are no fields, in place of "no settings" (a
   *  dialog that shows other settings beside the form). */
  emptyText?: string
  className?: string
}

type Load =
  | { instance: InstanceId; status: "ready"; view: SettingsView }
  | { instance: InstanceId; status: "failed"; message: string }

type Busy = "save" | "reset" | "secret" | null

const EMPTY_DRAFT: FormDraft = {
  drafts: keyedRecord<FieldDraft>(),
  explicit: keyedRecord<boolean>(),
}
const NO_ERRORS = keyedRecord<FormProblem>()
const NO_KEYS: ReadonlySet<string> = new Set()

/** The readable text of a rejected command (the extension error's message
 *  when there is one, not its JSON). */
function messageOf(error: unknown): string {
  const message = extErrorOf(error)?.message.trim()
  return message || toErrorMessage(error)
}

/** The write was refused because the record or link changed since the read
 *  (`SettingsError::Stale` → `conflict` → `already_exists`). */
function isSettingsChanged(error: unknown): boolean {
  return (
    isExtError(error, "conflict") ||
    extractAppCommandError(error)?.code === "already_exists"
  )
}

export function ExtensionSettingsForm({
  instance,
  onSaved,
  onCancel,
  emptyText,
  className,
}: ExtensionSettingsFormProps) {
  const t = useTranslations("extensions.U4")
  const text = useExtensionText()
  const problemText = useProblemText()

  const [load, setLoad] = useState<Load | null>(null)
  const [form, setForm] = useState<FormDraft>(EMPTY_DRAFT)
  const [attempted, setAttempted] = useState(false)
  const [busy, setBusy] = useState<Busy>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  // Fields edited since the view was last adopted with its drafts.
  const [edited, setEdited] = useState<ReadonlySet<string>>(NO_KEYS)
  const [saved, setSaved] = useState(false)
  const [reloadToken, setReloadToken] = useState(0)
  // Bumped by every read and by a change of instance: an answer that comes
  // back after a newer read started (or for another instance) is dropped.
  const readSeq = useRef(0)

  useEffect(() => {
    let live = true
    readSeq.current += 1
    const seq = readSeq.current
    getExtensionSettings(instance).then(
      (view) => {
        if (!live || seq !== readSeq.current) return
        setLoad({ instance, status: "ready", view })
        setForm(initialDraft(view))
        setEdited(NO_KEYS)
        setSaved(false)
        setAttempted(false)
        setNotice(null)
        setActionError(null)
      },
      (error: unknown) => {
        if (!live || seq !== readSeq.current) return
        setLoad({ instance, status: "failed", message: messageOf(error) })
      }
    )
    return () => {
      live = false
    }
  }, [instance, reloadToken])

  const view =
    load && load.instance === instance && load.status === "ready"
      ? load.view
      : null
  const built = useMemo(
    () => (view ? buildValues(view.schema, form) : null),
    [view, form]
  )

  /** Shows `next` (a write's answer); `resetDrafts` drops unsaved edits. */
  const adopt = (seq: number, next: SettingsView, resetDrafts: boolean) => {
    if (seq !== readSeq.current) return false
    setLoad({ instance, status: "ready", view: next })
    if (resetDrafts) {
      setForm(initialDraft(next))
      setEdited(NO_KEYS)
      setAttempted(false)
    }
    return true
  }

  /** The write was refused as stale: read again and say why. */
  const reread = async () => {
    readSeq.current += 1
    const seq = readSeq.current
    try {
      const fresh = await getExtensionSettings(instance)
      if (adopt(seq, fresh, true)) setNotice(t("changed"))
    } catch (error) {
      if (seq !== readSeq.current) return
      setLoad({ instance, status: "failed", message: messageOf(error) })
    }
  }

  const retry = () => {
    setLoad(null)
    setReloadToken((token) => token + 1)
  }

  const save = async () => {
    if (!view || !built || busy) return
    setAttempted(true)
    setNotice(null)
    setActionError(null)
    setSaved(false)
    if (Object.keys(built.errors).length > 0) return
    const seq = readSeq.current
    setBusy("save")
    try {
      const next = await saveExtensionSettings(
        view.instance,
        view.target,
        built.values
      )
      if (adopt(seq, next, true)) {
        setSaved(true)
        onSaved?.(next)
      }
    } catch (error) {
      if (seq !== readSeq.current) return
      if (isSettingsChanged(error)) await reread()
      else setActionError(t("saveFailed", { message: messageOf(error) }))
    } finally {
      setBusy(null)
    }
  }

  const reset = async () => {
    if (!view || busy) return
    setNotice(null)
    setActionError(null)
    setSaved(false)
    const seq = readSeq.current
    setBusy("reset")
    try {
      const next = await resetExtensionSettings(view.instance, view.target)
      if (adopt(seq, next, true)) {
        setSaved(true)
        onSaved?.(next)
      }
    } catch (error) {
      if (seq !== readSeq.current) return
      if (isSettingsChanged(error)) await reread()
      else setActionError(t("resetFailed", { message: messageOf(error) }))
    } finally {
      setBusy(null)
    }
  }

  /**
   * Writes (`value`) or clears (`null`) one secret. Unsaved edits of other
   * fields stay. `failure` is the text to show, `null` on success; `stale`
   * says the form was re-read because the settings had changed.
   */
  const writeSecret = async (
    key: SettingKey,
    value: string | null
  ): Promise<{ failure: string | null; stale: boolean }> => {
    if (!view || busy) return { failure: t("busy"), stale: false }
    setNotice(null)
    setActionError(null)
    const seq = readSeq.current
    setBusy("secret")
    try {
      const next = await setExtensionSettingSecret(
        view.instance,
        view.target,
        key,
        value
      )
      if (adopt(seq, next, false)) onSaved?.(next)
      return { failure: null, stale: false }
    } catch (error) {
      if (seq !== readSeq.current) return { failure: t("changed"), stale: true }
      if (isSettingsChanged(error)) {
        await reread()
        return { failure: t("changed"), stale: true }
      }
      return {
        failure: t("secret.failed", { message: messageOf(error) }),
        stale: false,
      }
    } finally {
      setBusy(null)
    }
  }

  const setSecret = async (key: SettingKey, value: string) =>
    (await writeSecret(key, value)).failure

  const clearSecret = async (key: SettingKey) => {
    const { failure, stale } = await writeSecret(key, null)
    // A stale clear already re-read the form and shows the "changed" notice.
    if (failure !== null && !stale) setActionError(failure)
  }

  if (!load || load.instance !== instance) {
    return (
      <div
        role="status"
        className={cn(
          "flex items-center gap-2 py-6 text-xs text-muted-foreground",
          className
        )}
      >
        <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
        {t("loading")}
      </div>
    )
  }

  if (load.status === "failed" || !view) {
    return (
      <div className={cn("min-w-0 space-y-3", className)}>
        <SettingsError>
          {t("loadFailed", {
            message: load.status === "failed" ? load.message : "",
          })}
        </SettingsError>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {onCancel && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={onCancel}
            >
              {t("actions.cancel")}
            </Button>
          )}
          <Button type="button" size="sm" onClick={retry}>
            {t("retry")}
          </Button>
        </div>
      </div>
    )
  }

  const fields = schemaFields(view.schema)
  const fieldKeys = new Set(fields.map((field) => field.key))
  const issues: SettingsIssue[] = view.issues ?? []
  const generalIssues = issues.filter(
    (issue) => !issue.key || !fieldKeys.has(issue.key)
  )
  const setSecretKeys = new Set(view.setSecretKeys ?? [])
  const clientErrors: Record<string, FormProblem> =
    attempted && built ? built.errors : NO_ERRORS
  const clientErrorCount = Object.keys(clientErrors).length
  const disabled = busy !== null
  // Without fields there is nothing to write, unless the stored settings need
  // repair (keys an empty schema no longer has): saving the empty set fixes
  // them.
  const canWrite = fields.length > 0 || issues.length > 0

  /** Backend issues of `key` (until the field is edited), then the form's
   *  own problem, without repeats. */
  const problemsOf = (key: string): string[] => {
    const texts = edited.has(key)
      ? []
      : issues
          .filter((issue) => issue.key === key)
          .map((issue) => problemText(issue.problem))
    const own = ownEntry(clientErrors, key)
    if (own) texts.push(problemText(own))
    return [...new Set(texts)]
  }

  const setDraft = (key: string, draft: FieldDraft) => {
    setForm((current) => editDraft(current, key, draft))
    setEdited((current) =>
      current.has(key) ? current : new Set([...current, key])
    )
    setSaved(false)
  }

  return (
    <div className={cn("min-w-0 space-y-4", className)}>
      {issues.length > 0 && (
        <FailureNote>
          <p className="font-medium">{t("repair.title")}</p>
          <p className="text-muted-foreground">{t("repair.hint")}</p>
          {generalIssues.length > 0 && (
            <ul className="mt-1 list-disc space-y-0.5 ps-4">
              {generalIssues.map((issue, index) => (
                <li key={index} className="break-words">
                  {issue.key
                    ? t("issueAt", {
                        key: issue.key,
                        message: problemText(issue.problem),
                      })
                    : problemText(issue.problem)}
                </li>
              ))}
            </ul>
          )}
        </FailureNote>
      )}
      {notice && <FailureNote role="status">{notice}</FailureNote>}
      {actionError && <SettingsError>{actionError}</SettingsError>}

      {fields.length === 0 ? (
        <p className="text-xs text-muted-foreground">
          {emptyText ?? t("noSettings")}
        </p>
      ) : (
        <div className="min-w-0 space-y-4">
          {fields.map((field) => {
            const title = text(field.title) || field.key
            const description = text(field.description) || undefined
            const placeholder = text(field.placeholder) || undefined
            if (field.secret) {
              return (
                <SecretField
                  key={field.key}
                  title={title}
                  description={description}
                  placeholder={placeholder}
                  required={field.required === true}
                  multiline={field.multiline === true}
                  isSet={setSecretKeys.has(field.key)}
                  disabled={disabled}
                  problems={problemsOf(field.key)}
                  onSet={(value) => setSecret(field.key, value)}
                  onClear={() => void clearSecret(field.key)}
                />
              )
            }
            const choiceTitles = (field.enum ?? []).map(
              (option, index) =>
                text(field.enumTitles?.[index]) || valueText(option)
            )
            return (
              <FieldRow
                key={field.key}
                field={field}
                draft={ownEntry(form.drafts, field.key)}
                title={title}
                description={description}
                placeholder={placeholder}
                choiceTitles={choiceTitles}
                disabled={disabled}
                problems={problemsOf(field.key)}
                onChange={(draft) => setDraft(field.key, draft)}
              />
            )
          })}
        </div>
      )}

      {clientErrorCount > 0 && (
        <p role="alert" className="text-xs text-destructive">
          {t("fixFields")}
        </p>
      )}

      {(canWrite || onCancel) && (
        <div className="flex flex-wrap items-center gap-2 border-t pt-3">
          {canWrite && (
            // Outlined, not ghost: its edge is where the fields start, at
            // rest and on hover alike.
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={disabled}
              onClick={() => void reset()}
            >
              {busy === "reset" && (
                <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
              )}
              {t("actions.reset")}
            </Button>
          )}
          {saved && (
            <span role="status" className="text-xs text-muted-foreground">
              {t("saved")}
            </span>
          )}
          <span className="ms-auto" />
          {onCancel && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={busy === "save" || busy === "reset"}
              onClick={onCancel}
            >
              {canWrite ? t("actions.cancel") : t("actions.close")}
            </Button>
          )}
          {canWrite && (
            <Button
              type="button"
              size="sm"
              disabled={disabled}
              onClick={() => void save()}
            >
              {busy === "save" && (
                <Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
              )}
              {t("actions.save")}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}
