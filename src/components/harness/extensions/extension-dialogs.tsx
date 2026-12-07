"use client"

/**
 * The dialog the Extensions section (or the discovery page's index list)
 * has open, drawn from the `EXTENSIONS_DIALOG` slot. Only one at a time;
 * each is keyed by its id, so opening another starts it fresh.
 */

import { useCallback } from "react"

import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import type {
  InstallConfirmResponse,
  InstallPreviewResponse,
} from "@/lib/extensions/types.gen"
import { DevLinkDialog } from "./dev-link-dialog"
import {
  closeExtensionsDialog,
  EXTENSIONS_DIALOG,
  EXTENSIONS_SELECTED,
  openPreviewDialog,
  reloadExtensionsView,
} from "./extensions-state"
import { InstallPreviewDialog } from "./install-preview-dialog"
import { InstallFromSourceDialog } from "./install-source-dialog"
import { ExtensionLogsDialog } from "./logs-dialog"
import { ExtensionSettingsDialog } from "./settings-dialog"
import { ExtensionSourcesDialog } from "./sources-dialog"
import { UninstallExtensionDialog } from "./uninstall-dialog"

export function ExtensionDialogs() {
  const { slots } = useHarnessView()
  const [dialog] = useHarnessSlot(EXTENSIONS_DIALOG)

  const close = useCallback(
    (id: number) => {
      closeExtensionsDialog(slots, id)
      reloadExtensionsView(slots)
    },
    [slots]
  )

  const previewed = useCallback(
    (staged: InstallPreviewResponse) => openPreviewDialog(slots, staged),
    [slots]
  )

  const installed = useCallback(
    (result: InstallConfirmResponse) => {
      slots.set(EXTENSIONS_SELECTED, result.id)
    },
    [slots]
  )

  if (!dialog) return null
  switch (dialog.kind) {
    case "installSource":
      return (
        <InstallFromSourceDialog
          key={dialog.id}
          open
          onOpenChange={(open) => {
            if (!open) closeExtensionsDialog(slots, dialog.id)
          }}
          onPreviewed={previewed}
        />
      )
    case "preview":
      return (
        <InstallPreviewDialog
          key={dialog.id}
          staged={dialog.staged}
          onClose={() => close(dialog.id)}
          onInstalled={installed}
        />
      )
    case "uninstall":
      return (
        <UninstallExtensionDialog
          key={dialog.id}
          item={dialog.item}
          dataBytes={dialog.dataBytes}
          onClose={() => close(dialog.id)}
        />
      )
    case "settings":
      return (
        <ExtensionSettingsDialog
          key={dialog.id}
          item={dialog.item}
          onClose={() => close(dialog.id)}
        />
      )
    case "logs":
      return (
        <ExtensionLogsDialog
          key={dialog.id}
          instance={dialog.instance}
          onClose={() => closeExtensionsDialog(slots, dialog.id)}
        />
      )
    case "sources":
      return (
        <ExtensionSourcesDialog
          key={dialog.id}
          onClose={() => closeExtensionsDialog(slots, dialog.id)}
        />
      )
    case "devLink":
      return (
        <DevLinkDialog
          key={dialog.id}
          relink={dialog.relink}
          onClose={() => close(dialog.id)}
        />
      )
    default:
      return null
  }
}
