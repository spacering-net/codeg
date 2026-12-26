"use client"

import { useEffect, useState } from "react"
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
      className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-primary/30 bg-primary/5 p-3"
    >
      <div className="min-w-0 flex-[1_1_16rem] text-xs leading-5">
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
        size="sm"
        variant="outline"
        className="ms-auto"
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
