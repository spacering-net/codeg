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
      className="flex items-start gap-2.5 rounded-xl bg-muted/70 px-3 py-2"
    >
      <span className="flex h-6 shrink-0 items-center">
        <Info aria-hidden className="size-4 text-muted-foreground" />
      </span>
      <div className="min-w-0 flex-1 py-0.5 text-xs leading-5">
        <p>{t("moved")}</p>
        {from && (
          <p>
            {from === to || !to
              ? t("same", { from })
              : t("renamed", { from, to })}
          </p>
        )}
      </div>
      <Button
        type="button"
        size="xs"
        variant="ghost"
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
