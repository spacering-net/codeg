"use client"

/**
 * "Uninstall <title>?" (prototype ⑤): what goes with it (files, data of the
 * given size, settings and setting secrets), then `extensions_uninstall`.
 * Export name and props are final.
 */

import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import { uninstallExtension } from "@/lib/extensions/api"
import { extensionIdOf } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { useExtensionLabels } from "./extension-parts"
import { EXTENSIONS_SELECTED, extMessageOf } from "./extensions-state"

export interface UninstallExtensionDialogProps {
  item: ExtensionListItem
  /** The data directory's size, when the detail read it. */
  dataBytes?: number | null
  onClose: () => void
}

export function UninstallExtensionDialog({
  item,
  dataBytes,
  onClose,
}: UninstallExtensionDialogProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const labels = useExtensionLabels()
  const view = useOptionalHarnessView()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const title = text(item.title) || item.instance

  const uninstall = async () => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await uninstallExtension(extensionIdOf(item.instance))
      view?.slots.set(EXTENSIONS_SELECTED, (prev) =>
        prev === item.instance ? null : prev
      )
      toast.success(t("uninstall.done", { title }))
      onClose()
    } catch (failure) {
      setError(extMessageOf(failure))
      setBusy(false)
    }
  }

  return (
    <McpDialogFrame
      title={t("uninstall.title", { title })}
      onRequestClose={() => {
        if (!busy) onClose()
      }}
      footer={
        <>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            variant="destructive"
            disabled={busy}
            onClick={() => void uninstall()}
          >
            {busy && <Loader2 aria-hidden="true" className="animate-spin" />}
            {t("uninstall.confirm")}
          </Button>
        </>
      }
    >
      <div className="space-y-3 text-sm">
        <p>
          {dataBytes != null
            ? t("uninstall.removesWithSize", { size: labels.bytes(dataBytes) })
            : t("uninstall.removes")}
        </p>
        <p className="text-muted-foreground">{t("uninstall.afterwards")}</p>
        {error && (
          <FailureNote>
            <p className="font-medium">{t("uninstall.failed")}</p>
            <p>{error}</p>
          </FailureNote>
        )}
      </div>
    </McpDialogFrame>
  )
}
