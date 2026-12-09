"use client"

/**
 * The consent dialog for a staged preview (prototype ④⑤): grants, the
 * high-impact abilities ("runs code", "can answer permissions", "can rewrite
 * prompts", "adds agent tools"), the source label, the fingerprint; for an
 * update or a source replacement the grant changes. Install / agree confirms
 * (`extensions_confirm_install` with `preview.consentSha256`); cancel
 * discards (`extensions_discard_preview`); a drifted selector offers
 * "preview again". Export name and props are final.
 */

import { useEffect, useRef, useState, type ReactNode } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { MachineText } from "@/components/harness/machine-text"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { confirmInstall, discardPreview } from "@/lib/extensions/api"
import { extErrorReason } from "@/lib/extensions/errors"
import { useExtensionText } from "@/lib/extensions/text"
import { useExtensionsStore } from "@/stores/extensions-store"
import type {
  ExtensionPreview,
  InstallConfirmResponse,
  InstallPreviewResponse,
  SourceView,
} from "@/lib/extensions/types.gen"
import {
  GrantChanges,
  GrantList,
  HighImpactMarks,
  SourceLabel,
  shortHash,
} from "./extension-parts"
import {
  extMessageOf,
  forgetPreviewOrigin,
  PreviewAbandoned,
  previewOriginOf,
  refreshedOrigin,
  stagePreview,
} from "./extensions-state"

export interface InstallPreviewDialogProps {
  staged: InstallPreviewResponse
  /** Closed: installed, cancelled (preview discarded) or failed. */
  onClose: () => void
  onInstalled?: (installed: InstallConfirmResponse) => void
}

/** Why the backend refused to install, as `ExtError.data.reason` says. */
type Refusal =
  | "previewExpired"
  | "consentMismatch"
  | "recordChanged"
  | "selectorMoved"
  | "busy"

const REFUSALS: readonly Refusal[] = [
  "previewExpired",
  "consentMismatch",
  "recordChanged",
  "selectorMoved",
  "busy",
]

function refusalOf(error: unknown): Refusal | null {
  const reason = extErrorReason(error)
  return REFUSALS.find((known) => known === reason) ?? null
}

/** Discard the staged preview a dialog still holds, once. */
function dropPending(ref: { current: string | null }): void {
  const pending = ref.current
  if (!pending) return
  ref.current = null
  forgetPreviewOrigin(pending)
  void discardPreview(pending).catch(() => {})
}

type Failure =
  | { kind: "refused"; reason: Refusal; message: string }
  | { kind: "failed"; message: string }

/** The source as written and what it resolved to. */
function SourceLines({ source }: { source: SourceView }) {
  return (
    <p className="text-xs text-muted-foreground">
      <MachineText>{source.spec}</MachineText>
      {source.resolved && (
        <>
          {" → "}
          <MachineText>{source.resolved}</MachineText>
        </>
      )}
    </p>
  )
}

function Block({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="min-w-0 space-y-2">
      <h3 className="text-sm font-semibold">{title}</h3>
      {children}
    </section>
  )
}

export function InstallPreviewDialog({
  staged,
  onClose,
  onInstalled,
}: InstallPreviewDialogProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  // "Preview again" replaces the staged preview in place.
  const [current, setCurrent] = useState(staged)
  const [busy, setBusy] = useState<"installing" | "repreviewing" | null>(null)
  const [failure, setFailure] = useState<Failure | null>(null)
  // The preview to discard if the dialog goes without installing.
  const pendingRef = useRef<string | null>(staged.previewId)
  const closedRef = useRef(false)

  // Leaving by any way but "install" drops the staged files. Deferred a
  // tick: StrictMode's rehearsal unmount mounts again at once, and must not
  // throw the preview away.
  useEffect(() => {
    closedRef.current = false
    return () => {
      closedRef.current = true
      window.setTimeout(() => {
        if (closedRef.current) dropPending(pendingRef)
      }, 0)
    }
  }, [])

  const preview: ExtensionPreview = current.preview
  const title = text(preview.title) || preview.id
  const existing = preview.existing ?? null
  const change = existing?.change ?? null

  const cancel = () => {
    if (busy === "installing") return
    // At once: a "preview again" still on its way must not stage anything.
    closedRef.current = true
    dropPending(pendingRef)
    onClose()
  }

  const install = async () => {
    if (busy) return
    setBusy("installing")
    setFailure(null)
    try {
      const result = await confirmInstall(
        current.previewId,
        preview.consentSha256
      )
      // Committed: nothing left to discard.
      pendingRef.current = null
      forgetPreviewOrigin(current.previewId)
      // One message. An extension waiting for its settings is installed
      // fine: the next step is the user's (filling them in), not a fault.
      const updated = change === "update"
      toast.success(
        result.settingsNeedRepair
          ? updated
            ? t("preview.updatedNeedsSettings", {
                title,
                version: result.version,
              })
            : t("preview.settingsNeedRepair", { title })
          : updated
            ? t("preview.updated", { title, version: result.version })
            : t("preview.installed", { title })
      )
      onInstalled?.(result)
      onClose()
    } catch (error) {
      const reason = refusalOf(error)
      setFailure(
        reason
          ? { kind: "refused", reason, message: extMessageOf(error) }
          : { kind: "failed", message: extMessageOf(error) }
      )
      setBusy(null)
    }
  }

  const origin = previewOriginOf(current.previewId)
  const keepGoing = () =>
    !closedRef.current && useExtensionsStore.getState().enabled
  const repreview = async () => {
    if (busy || !origin) return
    setBusy("repreviewing")
    const old = current.previewId
    try {
      const fresh = await refreshedOrigin(origin, keepGoing)
      // Closed, or extensions switched off, while the index was read: stage
      // nothing.
      if (!keepGoing()) return
      const result = await stagePreview(fresh)
      if (closedRef.current) {
        if (result.kind === "staged") {
          void discardPreview(result.staged.previewId).catch(() => {})
        }
        return
      }
      if (result.kind === "upToDate") {
        toast.info(t("actions.upToDate", { version: result.version }))
        onClose()
        return
      }
      if (result.staged.preview.id !== preview.id) {
        // The source now holds another extension: not this one's preview.
        forgetPreviewOrigin(result.staged.previewId)
        void discardPreview(result.staged.previewId).catch(() => {})
        setFailure((prev) =>
          prev?.kind === "refused"
            ? {
                ...prev,
                message: t("actions.replaceMismatch", {
                  found: result.staged.preview.id,
                  expected: preview.id,
                }),
              }
            : prev
        )
        return
      }
      pendingRef.current = result.staged.previewId
      forgetPreviewOrigin(old)
      void discardPreview(old).catch(() => {})
      setCurrent(result.staged)
      setFailure(null)
    } catch (error) {
      if (error instanceof PreviewAbandoned || !keepGoing()) return
      // Still refused: "preview again" stays on offer, with the new reason.
      const message = extMessageOf(error)
      setFailure((prev) =>
        prev?.kind === "refused"
          ? { ...prev, message }
          : { kind: "failed", message }
      )
    } finally {
      if (!closedRef.current) setBusy(null)
    }
  }

  const heading =
    change === "update"
      ? t("preview.title.update", { title })
      : change === "replaceSource"
        ? t("preview.title.replaceSource", { title })
        : change === "reinstall"
          ? t("preview.title.reinstall", { title })
          : t("preview.title.install", { title })
  const confirmLabel =
    change === "update"
      ? t("preview.confirm.update")
      : change === "replaceSource"
        ? t("preview.confirm.replaceSource")
        : change === "reinstall"
          ? t("preview.confirm.reinstall")
          : t("preview.confirm.install")
  // Anything already consented to that comes back changed needs a new "yes".
  const asksAgain = change === "update" || change === "replaceSource"
  const refused = failure?.kind === "refused" ? failure.reason : null
  const canRepreview =
    origin !== null &&
    (refused === "selectorMoved" ||
      refused === "previewExpired" ||
      refused === "consentMismatch" ||
      refused === "recordChanged")

  return (
    <McpDialogFrame
      title={heading}
      description={`${preview.id} · ${t("row.version", { version: preview.version })}`}
      onRequestClose={cancel}
      size="wide"
      step={current.previewId}
      footer={
        <>
          <span
            className="me-auto font-mono text-xs text-muted-foreground"
            title={preview.consentSha256}
          >
            {t("preview.fingerprint", {
              hash: shortHash(preview.consentSha256),
            })}
          </span>
          <Button
            type="button"
            variant="outline"
            disabled={busy === "installing"}
            onClick={cancel}
          >
            {asksAgain ? t("preview.notNow") : t("common.cancel")}
          </Button>
          {canRepreview ? (
            <Button
              type="button"
              disabled={busy !== null}
              onClick={() => void repreview()}
            >
              {busy === "repreviewing" && (
                <Loader2 aria-hidden="true" className="animate-spin" />
              )}
              {t("preview.repreview")}
            </Button>
          ) : (
            <Button
              type="button"
              disabled={busy !== null}
              onClick={() => void install()}
            >
              {busy === "installing" && (
                <Loader2 aria-hidden="true" className="animate-spin" />
              )}
              {confirmLabel}
            </Button>
          )}
        </>
      }
    >
      <div className="space-y-5">
        {failure && (
          <FailureNote>
            <p className="font-medium">
              {failure.kind === "refused"
                ? t(`preview.refused.${failure.reason}`)
                : t("preview.failed")}
            </p>
            <p>{failure.message}</p>
          </FailureNote>
        )}

        {change === "replaceSource" && existing ? (
          <Block title={t("preview.replace.title")}>
            <div className="grid grid-cols-[4rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-sm">
              <span className="text-xs text-muted-foreground">
                {t("preview.replace.from")}
              </span>
              <div className="min-w-0">
                <SourceLabel source={existing.source} />
                <SourceLines source={existing.source} />
              </div>
              <span className="text-xs text-muted-foreground">
                {t("preview.replace.to")}
              </span>
              <div className="min-w-0">
                <SourceLabel source={preview.source} />
                <SourceLines source={preview.source} />
              </div>
            </div>
            <p className="text-xs text-muted-foreground">
              {t("preview.replace.keeps")}
            </p>
          </Block>
        ) : (
          <Block title={t("preview.source")}>
            <SourceLabel source={preview.source} className="text-sm" />
            <SourceLines source={preview.source} />
            {preview.contentSha256 && (
              <p
                className="font-mono text-xs text-muted-foreground"
                title={preview.contentSha256}
              >
                {t("detail.integrity.treeHash", {
                  hash: shortHash(preview.contentSha256),
                })}
              </p>
            )}
          </Block>
        )}

        {change === "update" && existing && (
          <p className="text-sm">
            {t("preview.versionChange", {
              from: existing.version,
              to: preview.version,
            })}
          </p>
        )}

        {asksAgain && (
          <div
            role="note"
            className="rounded-lg bg-tone-warning/10 px-3 py-2 text-sm"
          >
            {t("preview.agreeAgain")}
          </div>
        )}

        {preview.runsCode && (
          <div
            role="note"
            className="rounded-lg bg-tone-warning/10 px-3 py-2 text-sm"
          >
            <span className="font-medium">{t("preview.runsCode.title")}</span>{" "}
            {t("preview.runsCode.body")}
          </div>
        )}

        {preview.highImpact.length > 0 && (
          <Block title={t("preview.attention")}>
            <HighImpactMarks abilities={preview.highImpact} />
          </Block>
        )}

        {preview.grantChanges && (
          <Block title={t("preview.changes")}>
            <GrantChanges diff={preview.grantChanges} />
          </Block>
        )}

        <Block title={t("preview.grants")}>
          <GrantList grants={preview.grants} />
        </Block>

        {preview.notes.length > 0 && (
          <Block title={t("preview.notes")}>
            <ul className="list-disc space-y-1 ps-5 text-sm text-muted-foreground">
              {preview.notes.map((note, index) => (
                <li key={index}>{note}</li>
              ))}
            </ul>
          </Block>
        )}
      </div>
    </McpDialogFrame>
  )
}
