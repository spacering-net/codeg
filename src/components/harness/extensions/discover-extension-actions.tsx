"use client"

/**
 * "Install" on an official extension's detail in Discover (SRN kind
 * `extension`, prototype ⑩): stages `{kind: "srn", itemRef}` and opens the
 * same consent dialog as every other install.
 *
 * Not registered yet: `DISCOVER_KIND_VIEWS` is keyed by `HarnessKnownKind`,
 * which gains `extension` only when the checkpoint regenerates
 * `api-schema.ts` (plan deltas D34). The integrator adds
 * `extension: { Body: …, Actions: ExtensionInstallActions }` then.
 */

import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import type { DiscoverDetailActionsProps } from "@/components/harness/discover/detail-kinds"
import { useHarnessView } from "@/contexts/harness-view-context"
import { useExtensionsStore } from "@/stores/extensions-store"
import { ExtensionDialogs } from "./extension-dialogs"
import {
  extMessageOf,
  openPreviewDialog,
  stagePreview,
} from "./extensions-state"

export function ExtensionInstallActions({ item }: DiscoverDetailActionsProps) {
  const t = useTranslations("extensions.U1")
  const enabled = useExtensionsStore((state) => state.enabled)
  const { slots } = useHarnessView()
  const [busy, setBusy] = useState(false)

  if (!enabled) {
    return (
      <p className="text-xs text-muted-foreground">{t("discover.switchOff")}</p>
    )
  }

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

  return (
    <>
      <Button
        type="button"
        size="sm"
        disabled={busy}
        className="max-md:h-10"
        onClick={() => void install()}
      >
        {busy && <Loader2 aria-hidden="true" className="animate-spin" />}
        {t("discover.install")}
      </Button>
      {/* The detail stands in for the list, and with it the list's host. */}
      <ExtensionDialogs />
    </>
  )
}
