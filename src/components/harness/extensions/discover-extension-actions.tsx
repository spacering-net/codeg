"use client"

/**
 * What an official extension's detail in Discover offers (SRN kind
 * `extension`, prototype ⑩): "Install", which stages `{kind: "srn",
 * itemRef}` and opens the same consent dialog as every other install — or,
 * once this item is installed from the catalog, "Update" when a newer
 * version is out and "Manage", which opens it in the Extensions section.
 *
 * Registered as the `extension` kind's actions in `DISCOVER_KIND_VIEWS`.
 */

import { useEffect, useState } from "react"
import { ArrowUpCircle, Download, Loader2, Settings2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import type { DiscoverDetailActionsProps } from "@/components/harness/discover/detail-kinds"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { useOpenHarness } from "@/hooks/use-open-harness"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { useExtensionsStore } from "@/stores/extensions-store"
import { useExtensionActions } from "./extension-actions"
import { ExtensionDialogs } from "./extension-dialogs"
import {
  EXTENSIONS_LIST,
  extMessageOf,
  openPreviewDialog,
  reloadExtensions,
  stagePreview,
} from "./extensions-state"

/** The catalog item an installed extension came from: its source spec is
 *  `srn:<publisher>/<name>`, with `@<revision>` when one was pinned. */
function srnRefOf(item: ExtensionListItem): string | null {
  if (item.source.kind !== "srn") return null
  const spec = item.source.spec
  if (!spec.startsWith("srn:")) return null
  const ref = spec.slice("srn:".length)
  const at = ref.indexOf("@")
  return (at < 0 ? ref : ref.slice(0, at)).toLowerCase()
}

/** The installed extension that came from this catalog item, if any. */
export function installedFromItem(
  list: readonly ExtensionListItem[] | null,
  itemRef: string
): ExtensionListItem | null {
  const ref = itemRef.toLowerCase()
  return list?.find((entry) => srnRefOf(entry) === ref) ?? null
}

export function ExtensionInstallActions({ item }: DiscoverDetailActionsProps) {
  const t = useTranslations("extensions.U1")
  const enabled = useExtensionsStore((state) => state.enabled)
  const { slots } = useHarnessView()
  const { openHarness } = useOpenHarness()
  const actions = useExtensionActions()
  const [list] = useHarnessSlot(EXTENSIONS_LIST)
  const [busy, setBusy] = useState(false)

  // The installed list is the Extensions section's; Discover may be the
  // first page that needs it.
  useEffect(() => {
    if (enabled && list.phase === "idle") void reloadExtensions(slots)
  }, [enabled, list.phase, slots])

  if (!enabled) {
    return (
      <p className="text-xs text-muted-foreground">{t("discover.switchOff")}</p>
    )
  }

  const installed = installedFromItem(list.value, item.ref)

  const install = async () => {
    if (busy) return
    setBusy(true)
    try {
      const result = await stagePreview({
        kind: "source",
        spec: { kind: "srn", itemRef: item.ref },
      })
      if (result.kind === "staged") openPreviewDialog(slots, result.staged)
    } catch (error) {
      toast.error(t("actions.previewFailed"), {
        description: extMessageOf(error),
      })
    } finally {
      setBusy(false)
    }
  }

  const newer = installed?.update?.kind === "available"
  const buttons = installed ? (
    <>
      {newer && (
        <Button
          type="button"
          size="sm"
          className="max-md:h-10"
          onClick={() => void actions.update(installed)}
        >
          <ArrowUpCircle aria-hidden="true" />
          {t("discover.update")}
        </Button>
      )}
      <Button
        type="button"
        size="sm"
        variant={newer ? "outline" : "default"}
        className="max-md:h-10"
        onClick={() =>
          openHarness({ section: "extensions", instance: installed.instance })
        }
      >
        <Settings2 aria-hidden="true" />
        {t("discover.manage")}
      </Button>
    </>
  ) : (
    <Button
      type="button"
      size="sm"
      disabled={busy}
      className="max-md:h-10"
      onClick={() => void install()}
    >
      {busy ? (
        <Loader2 aria-hidden="true" className="animate-spin" />
      ) : (
        <Download aria-hidden="true" />
      )}
      {t("discover.install")}
    </Button>
  )

  return (
    <>
      {buttons}
      {/* The detail stands in for the list, and with it the list's host.
          Kept in one place: the list can say "installed" while the consent
          dialog is still finishing, and a remount would drop its state. */}
      <ExtensionDialogs />
    </>
  )
}
