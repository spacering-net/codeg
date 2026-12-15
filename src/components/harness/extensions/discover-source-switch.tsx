"use client"

/**
 * The discovery page's source switch (prototype ⑩, plan §10.4): "Official"
 * plus each added index; an index's entries come from
 * `extensions_index_entries` and install through their `latest` spec (see
 * `discover-index-entries.tsx`). Export name and props are final.
 *
 * Shown only while extensions are on and at least one index is added: with
 * the official catalog alone there is nothing to switch between.
 */

import { useEffect } from "react"
import { useTranslations } from "next-intl"
import { ToggleGroup } from "radix-ui"

import {
  HARNESS_SEGMENT_CLASS,
  HARNESS_SEGMENTS_CLASS,
} from "@/components/harness/harness-styles"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { cn } from "@/lib/utils"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  DISCOVER_EXTENSION_SOURCE,
  ensureExtensionSources,
  EXTENSION_SOURCES,
  indexDisplayName,
  shownIndexUrl,
} from "./extensions-state"

/** `"official"` (SRN), or an index URL. */
export type DiscoverSource = "official" | { index: string }

export interface DiscoverSourceSwitchProps {
  value: DiscoverSource
  onChange: (next: DiscoverSource) => void
}

const OFFICIAL = "official"
const INDEX_PREFIX = "index:"

/**
 * The discovery page's source, as the page should use it: an index only
 * while extensions are on and that index is still added; the official
 * catalog otherwise.
 */
export function useDiscoverExtensionSource(): {
  enabled: boolean
  value: DiscoverSource
  onChange: (next: DiscoverSource) => void
  /** The index to list instead of the catalog, or `null`. */
  index: string | null
} {
  const enabled = useExtensionsStore((state) => state.enabled)
  const [value, setValue] = useHarnessSlot(DISCOVER_EXTENSION_SOURCE)
  const [sources] = useHarnessSlot(EXTENSION_SOURCES)
  const indexes = sources.value?.indexes ?? []
  const index =
    enabled &&
    value !== "official" &&
    indexes.some((status) => status.subscription.url === value.index)
      ? value.index
      : null
  return { enabled, value, onChange: setValue, index }
}

export function DiscoverSourceSwitch({
  value,
  onChange,
}: DiscoverSourceSwitchProps) {
  const t = useTranslations("extensions.U1")
  const enabled = useExtensionsStore((state) => state.enabled)
  const { slots } = useHarnessView()
  const [sources] = useHarnessSlot(EXTENSION_SOURCES)

  useEffect(() => {
    if (enabled) ensureExtensionSources(slots)
  }, [enabled, slots])

  if (!enabled) return null
  const indexes = sources.value?.indexes ?? []
  if (indexes.length === 0) return null

  const selected =
    value !== "official" &&
    indexes.some((status) => status.subscription.url === value.index)
      ? `${INDEX_PREFIX}${value.index}`
      : OFFICIAL

  return (
    <div className="flex min-w-0 items-center justify-center gap-2">
      <span className="shrink-0 text-xs text-muted-foreground">
        {t("discover.source")}
      </span>
      <ToggleGroup.Root
        type="single"
        value={selected}
        aria-label={t("discover.source")}
        onValueChange={(next) => {
          // Pressing the selected one again deselects: keep it.
          if (!next || next === selected) return
          onChange(
            next.startsWith(INDEX_PREFIX)
              ? { index: next.slice(INDEX_PREFIX.length) }
              : "official"
          )
        }}
        className={cn(HARNESS_SEGMENTS_CLASS, "max-w-full")}
      >
        <ToggleGroup.Item value={OFFICIAL} className={HARNESS_SEGMENT_CLASS}>
          {t("discover.official")}
        </ToggleGroup.Item>
        {indexes.map((status) => (
          <ToggleGroup.Item
            key={status.subscription.url}
            value={`${INDEX_PREFIX}${status.subscription.url}`}
            title={shownIndexUrl(status.subscription.url)}
            className={cn(HARNESS_SEGMENT_CLASS, "max-w-64 truncate")}
          >
            {indexDisplayName(status)}
          </ToggleGroup.Item>
        ))}
      </ToggleGroup.Root>
    </div>
  )
}

/**
 * Under Discover's "switched off" note while extensions are on
 * (`CODEG_HARNESS=off`, D39): the switch closes only the official center;
 * the self-installed sources still work.
 */
export function CatalogOffNote() {
  const t = useTranslations("extensions.U1")
  return (
    <p className="text-xs text-muted-foreground">{t("discover.catalogOff")}</p>
  )
}
