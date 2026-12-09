"use client"

/**
 * "Load a local folder (development)" (prototype ⑨, plan §9.3): a path on
 * the backend's machine (the native picker only on a local desktop), trust
 * and load (`extensions_dev_link`; `consentRequired` shows the preview and
 * calls again with its consent), and the "permissions changed" confirmation
 * after a hot reload. Export name and props are final.
 */

import { useEffect, useId, useState, type ReactNode } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { Label } from "@/components/ui/label"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { MachineText } from "@/components/harness/machine-text"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { linkDevFolder, unlinkDevFolder } from "@/lib/extensions/api"
import { devInstanceOf } from "@/lib/extensions/ids"
import { isLocalDesktop } from "@/lib/platform"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  DevLinkResponse,
  ExtensionId,
  ExtensionPreview,
  InstanceId,
} from "@/lib/extensions/types.gen"
import {
  GrantChanges,
  GrantList,
  HighImpactMarks,
  SourceLabel,
  shortHash,
} from "./extension-parts"
import { extMessageOf } from "./extensions-state"

export interface DevLinkDialogProps {
  /** Re-confirm an existing link whose grants changed. */
  relink?: { id: ExtensionId; path: string } | null
  onClose: () => void
}

type Step =
  | { kind: "path" }
  /** Asking the backend what the folder holds (the relink's first read). */
  | { kind: "reading" }
  | {
      kind: "consent"
      /** The folder the preview was read from: the one consent covers. */
      path: string
      preview: ExtensionPreview
      again: boolean
    }
  | { kind: "linked"; instance: InstanceId; pausedInstalled: boolean }
  | { kind: "unlinked" }

/** What `extensions_dev_link` answered, as the next step. */
function stepOf(answer: DevLinkResponse, path: string, again: boolean): Step {
  if (answer.kind === "linked") {
    return {
      kind: "linked",
      instance: answer.instance,
      pausedInstalled: answer.pausedInstalled,
    }
  }
  return { kind: "consent", path, preview: answer.preview, again }
}

export function DevLinkDialog({ relink, onClose }: DevLinkDialogProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const pathId = useId()
  const [path, setPath] = useState(relink?.path ?? "")
  const [step, setStep] = useState<Step>(
    relink ? { kind: "reading" } : { kind: "path" }
  )
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const localPicker = isLocalDesktop()

  // A link whose grants changed: read what it asks for now. Without a
  // consent the backend only answers the preview.
  const relinkPath = relink?.path ?? null
  useEffect(() => {
    if (relinkPath === null) return
    let cancelled = false
    linkDevFolder(relinkPath).then(
      (answer) => {
        if (!cancelled) setStep(stepOf(answer, relinkPath, false))
      },
      (failure: unknown) => {
        if (cancelled) return
        setError(extMessageOf(failure))
        setStep({ kind: "path" })
      }
    )
    return () => {
      cancelled = true
    }
  }, [relinkPath])

  const target = path.trim()

  const read = async () => {
    if (busy || target === "") return
    setBusy(true)
    setError(null)
    try {
      setStep(stepOf(await linkDevFolder(target), target, false))
    } catch (failure) {
      setError(extMessageOf(failure))
    } finally {
      setBusy(false)
    }
  }

  // Consent goes with the folder its preview was read from, never with
  // whatever the box holds now.
  const trust = async (folder: string, preview: ExtensionPreview) => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      const answer = await linkDevFolder(folder, preview.consentSha256)
      // Still asking: the grants changed again in between.
      setStep(stepOf(answer, folder, true))
    } catch (failure) {
      setError(extMessageOf(failure))
    } finally {
      setBusy(false)
    }
  }

  const unlink = async () => {
    if (busy || !relink) return
    setBusy(true)
    setError(null)
    try {
      await unlinkDevFolder(relink.id)
      setStep({ kind: "unlinked" })
    } catch (failure) {
      setError(extMessageOf(failure))
    } finally {
      setBusy(false)
    }
  }

  const spinner = busy ? (
    <Loader2 aria-hidden="true" className="animate-spin" />
  ) : null

  let body: ReactNode = null
  let footer: ReactNode = null
  switch (step.kind) {
    case "path":
      body = (
        <div className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor={pathId}>{t("dev.folder")}</Label>
            <DirectoryPathInput
              id={pathId}
              value={path}
              onValueChange={setPath}
              disabled={busy}
              placeholder={t("dev.placeholder")}
              browseLabel={t("dev.browse")}
            />
            <p className="text-xs text-muted-foreground">
              {localPicker ? t("dev.localHint") : t("dev.serverHint")}
            </p>
          </div>
          <p className="text-sm text-muted-foreground">{t("dev.explain")}</p>
        </div>
      )
      footer = (
        <>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            disabled={busy || target === ""}
            onClick={() => void read()}
          >
            {spinner}
            {t("dev.next")}
          </Button>
        </>
      )
      break
    case "reading":
      body = (
        <p role="status" className="text-sm text-muted-foreground">
          {t("dev.reading")}
        </p>
      )
      footer = (
        <Button type="button" variant="outline" onClick={onClose}>
          {t("common.cancel")}
        </Button>
      )
      break
    case "consent": {
      const preview = step.preview
      const changes = preview.grantChanges ?? null
      body = (
        <div className="space-y-5">
          {step.again && (
            <FailureNote role="status">{t("dev.changedAgain")}</FailureNote>
          )}
          <div className="space-y-1">
            <p className="text-sm font-medium">
              {text(preview.title) || preview.id}
              <span className="ms-2 text-xs font-normal text-muted-foreground">
                {preview.id} · {t("row.version", { version: preview.version })}
              </span>
            </p>
            <p className="text-xs text-muted-foreground">
              <MachineText breaks="path">{step.path}</MachineText>
            </p>
          </div>
          <div
            role="note"
            className="space-y-1 rounded-lg bg-tone-warning/10 px-3 py-2 text-sm"
          >
            <p className="font-medium">
              <SourceLabel source={preview.source} />
            </p>
            <p>{t("dev.trust", { instance: devInstanceOf(preview.id) })}</p>
          </div>
          {preview.existing && (
            <p className="text-sm text-muted-foreground">
              {t("dev.pausesInstalled", {
                version: preview.existing.version,
              })}
            </p>
          )}
          {preview.highImpact.length > 0 && (
            <HighImpactMarks abilities={preview.highImpact} />
          )}
          {relink && changes && (
            <section className="space-y-2">
              <h3 className="text-sm font-semibold">{t("dev.changes")}</h3>
              <GrantChanges diff={changes} />
              <p className="text-xs text-muted-foreground">
                {t("dev.stoppedUntilConfirmed")}
              </p>
            </section>
          )}
          <section className="space-y-2">
            <h3 className="text-sm font-semibold">{t("preview.grants")}</h3>
            <GrantList grants={preview.grants} />
          </section>
        </div>
      )
      footer = (
        <>
          <span
            className="me-auto font-mono text-xs text-muted-foreground"
            title={preview.consentSha256}
          >
            {t("preview.fingerprint", {
              hash: shortHash(preview.consentSha256),
            })}
          </span>
          {relink && (
            <Button
              type="button"
              variant="ghost"
              disabled={busy}
              onClick={() => void unlink()}
            >
              {t("actions.unlink")}
            </Button>
          )}
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            {relink ? t("preview.notNow") : t("common.cancel")}
          </Button>
          <Button
            type="button"
            disabled={busy}
            onClick={() => void trust(step.path, preview)}
          >
            {spinner}
            {relink ? t("dev.confirm") : t("dev.trustAndLoad")}
          </Button>
        </>
      )
      break
    }
    case "linked":
      body = (
        <div role="status" className="space-y-2 text-sm">
          <p>{t("dev.linked", { instance: step.instance })}</p>
          {step.pausedInstalled && (
            <p className="text-muted-foreground">{t("dev.pausedNote")}</p>
          )}
        </div>
      )
      footer = (
        <Button type="button" onClick={onClose}>
          {t("common.done")}
        </Button>
      )
      break
    case "unlinked":
      body = (
        <p role="status" className="text-sm">
          {t("dev.unlinkedResumes")}
        </p>
      )
      footer = (
        <Button type="button" onClick={onClose}>
          {t("common.done")}
        </Button>
      )
      break
  }

  return (
    <McpDialogFrame
      title={relink ? t("dev.relinkTitle") : t("dev.title")}
      onRequestClose={() => {
        if (!busy) onClose()
      }}
      size="wide"
      step={step.kind}
      footer={footer}
    >
      <div className="space-y-4">
        {body}
        {error && (
          <FailureNote>
            <p className="font-medium">{t("dev.failed")}</p>
            <p>{error}</p>
          </FailureNote>
        )}
      </div>
    </McpDialogFrame>
  )
}
