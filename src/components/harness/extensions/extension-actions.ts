"use client"

/**
 * What the extension rows and the detail can do, bound to the page's slots:
 * every write goes to the backend, says what went wrong in a toast, and
 * reads the list (and the open detail) again afterwards.
 */

import { useMemo } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useHarnessView } from "@/contexts/harness-view-context"
import {
  getExtension,
  restartExtension,
  setExtensionEnabled,
  unlinkDevFolder,
} from "@/lib/extensions/api"
import { extensionIdOf } from "@/lib/extensions/ids"
import type {
  ExtensionListItem,
  InstanceId,
  SourceSpec,
} from "@/lib/extensions/types.gen"
import {
  checkExtensionUpdatesNow,
  EXTENSION_DETAIL,
  EXTENSIONS_SELECTED,
  extMessageOf,
  openDevLinkDialog,
  openInstallSourceDialog,
  openPreviewDialog,
  openUninstallDialog,
  reloadExtensionsView,
  showExtensionTab,
  stagePreview,
  type PreviewOrigin,
} from "./extensions-state"

/** The one action a row offers beside its status, if any. */
export type RowAction =
  | "confirmDev"
  | "repair"
  | "restart"
  | "reinstall"
  | "update"

/** Which action goes with a row's status (prototype ②). */
export function rowActionOf(item: ExtensionListItem): RowAction | null {
  if (item.dev?.consentRequired) return "confirmDev"
  switch (item.status.kind) {
    case "settingsNeedRepair":
      return "repair"
    case "errored":
      return "restart"
    case "tampered":
      return "reinstall"
    case "active":
    case "disabled":
      return item.update?.kind === "available" ? "update" : null
    default:
      return null
  }
}

export function useExtensionActions() {
  const t = useTranslations("extensions.U1")
  const { slots } = useHarnessView()

  return useMemo(() => {
    const fail = (title: string, error: unknown) => {
      toast.error(title, { description: extMessageOf(error) })
    }

    /** Stage a preview and show its consent dialog. */
    const preview = async (origin: PreviewOrigin): Promise<void> => {
      try {
        const result = await stagePreview(origin)
        if (result.kind === "upToDate") {
          toast.info(t("actions.upToDate", { version: result.version }))
          return
        }
        openPreviewDialog(slots, result.staged)
      } catch (error) {
        fail(t("actions.previewFailed"), error)
      }
    }

    /** The source recorded for an installed extension (from the open
     *  detail when it is that one's, else read). */
    const recordedSource = async (
      instance: InstanceId
    ): Promise<SourceSpec | null> => {
      const shown = slots.get(EXTENSION_DETAIL)
      if (shown.instance === instance && shown.value) {
        return shown.value.sourceSpec ?? null
      }
      const detail = await getExtension(instance)
      return detail.sourceSpec ?? null
    }

    return {
      setEnabled: async (item: ExtensionListItem, enabled: boolean) => {
        try {
          await setExtensionEnabled(extensionIdOf(item.instance), enabled)
        } catch (error) {
          fail(
            enabled ? t("actions.enableFailed") : t("actions.disableFailed"),
            error
          )
        }
        reloadExtensionsView(slots, item.instance)
      },
      restart: async (instance: InstanceId) => {
        try {
          await restartExtension(instance)
        } catch (error) {
          fail(t("actions.restartFailed"), error)
        }
        reloadExtensionsView(slots, instance)
      },
      checkUpdates: (item: ExtensionListItem) =>
        checkExtensionUpdatesNow(slots, extensionIdOf(item.instance)),
      update: (item: ExtensionListItem) =>
        preview({ kind: "update", id: extensionIdOf(item.instance) }),
      reinstall: async (item: ExtensionListItem) => {
        let spec: SourceSpec | null
        try {
          spec = await recordedSource(item.instance)
        } catch (error) {
          fail(t("actions.previewFailed"), error)
          return
        }
        if (!spec) {
          toast.error(t("actions.noRecordedSource"))
          return
        }
        await preview({ kind: "source", spec })
      },
      replaceSource: (item: ExtensionListItem) =>
        openInstallSourceDialog(slots, extensionIdOf(item.instance)),
      /** The detail's Settings tab. */
      settings: (item: ExtensionListItem) =>
        showExtensionTab(slots, item.instance, "settings"),
      /** The detail's Logs tab. */
      logs: (instance: InstanceId) => showExtensionTab(slots, instance, "logs"),
      uninstall: (item: ExtensionListItem) => {
        const shown = slots.get(EXTENSION_DETAIL)
        const dataBytes =
          shown.instance === item.instance
            ? (shown.value?.dataBytes ?? null)
            : null
        openUninstallDialog(slots, item, dataBytes)
      },
      confirmDev: (item: ExtensionListItem) => {
        if (!item.dev) return
        openDevLinkDialog(slots, {
          id: extensionIdOf(item.instance),
          path: item.dev.path,
        })
      },
      unlink: async (item: ExtensionListItem) => {
        try {
          await unlinkDevFolder(extensionIdOf(item.instance))
          toast.success(
            item.dev?.pausedInstalled
              ? t("dev.unlinkedResumes")
              : t("dev.unlinked")
          )
        } catch (error) {
          fail(t("dev.unlinkFailed"), error)
          reloadExtensionsView(slots)
          return
        }
        // The link's own detail is gone with it.
        slots.set(EXTENSIONS_SELECTED, (prev) =>
          prev === item.instance ? null : prev
        )
        reloadExtensionsView(slots)
      },
    }
  }, [slots, t])
}

export type ExtensionActions = ReturnType<typeof useExtensionActions>
