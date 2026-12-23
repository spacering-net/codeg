"use client"

import { PanelsTopLeft } from "lucide-react"
import { useTranslations } from "next-intl"
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group"
import { useIslandGap } from "@/hooks/use-appearance"
import { ISLAND_GAPS, isIslandGap } from "@/lib/island-gap"

/** The gap between the desktop workspace's islands: compact, medium or roomy. */
export function IslandGapSection() {
  const t = useTranslations("AppearanceSettings")
  const { islandGap, setIslandGap } = useIslandGap()

  return (
    <section className="rounded-xl border bg-card p-4 space-y-4">
      <div className="flex items-center gap-2">
        <PanelsTopLeft className="h-4 w-4 text-muted-foreground" />
        <h2 className="text-sm font-semibold">{t("islandGap.sectionTitle")}</h2>
      </div>

      <p className="text-xs text-muted-foreground leading-5">
        {t("islandGap.sectionDescription")}
      </p>

      <ToggleGroup
        type="single"
        variant="outline"
        size="sm"
        spacing={0}
        value={islandGap}
        onValueChange={(value) => {
          // Clicking the pressed item reports "" — the choice is never
          // empty, so that click keeps the current gap.
          if (isIslandGap(value)) setIslandGap(value)
        }}
        aria-label={t("islandGap.sectionTitle")}
        className="bg-background"
      >
        {ISLAND_GAPS.map((gap) => (
          <ToggleGroupItem key={gap} value={gap}>
            {t(`islandGap.options.${gap}`)}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    </section>
  )
}
