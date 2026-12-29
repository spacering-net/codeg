"use client"

import { useEffect, useState } from "react"
import { Info } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import {
  listUpgradeNotes,
  upgradeNoteSeen,
  type UpgradeNote,
} from "@/lib/api/sources"
import type { AgentType } from "@/lib/types"

/** What the update made of the way this agent ran until then, said once. */
export function UpgradeNotice({ kind }: { kind: AgentType }) {
  const t = useTranslations("SourceSettings.upgrade")
  const [note, setNote] = useState<UpgradeNote | null>(null)

  useEffect(() => {
    let live = true
    listUpgradeNotes().then(
      (notes) => {
        if (live) setNote(notes.find((one) => one.kind === kind) ?? null)
      },
      // Said the next time the page is opened.
      () => {}
    )
    return () => {
      live = false
    }
  }, [kind])

  if (!note) return null
  const { from, to } = note
  return (
    <div
      role="status"
      className="flex items-center gap-2.5 rounded-xl border border-border/70 bg-muted/40 p-3 text-xs leading-5"
    >
      {/* As tall as a line, so that it is in the middle of the first one. */}
      <span className="flex h-5 shrink-0 items-center self-start">
        <Info aria-hidden className="size-4 text-muted-foreground" />
      </span>
      <div className="min-w-0 flex-1">
        <p>{t("moved")}</p>
        {from && (
          <p className="text-muted-foreground">
            {from === to || !to
              ? t("same", { from })
              : t("renamed", { from, to })}
          </p>
        )}
      </div>
      <Button
        type="button"
        size="xs"
        variant="outline"
        className="hover:bg-primary/10"
        onClick={() => {
          setNote(null)
          upgradeNoteSeen(kind).catch(() => {})
        }}
      >
        {t("seen")}
      </Button>
    </div>
  )
}
