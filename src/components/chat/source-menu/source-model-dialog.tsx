"use client"

import { useEffect } from "react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import {
  SourceModelList,
  useSourceModels,
} from "@/components/settings/agents/sources/source-model-list"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/** Asks which model the conversation goes on with on `source`, which hasn't
 *  its own. Mount it only while it asks. */
export function SourceModelDialog({
  source,
  onPicked,
  onClose,
}: {
  source: AgentInstanceId
  onPicked: (model: string) => void
  onClose: () => void
}) {
  const t = useTranslations("SourceMenu.model")
  const nameOf = useSourceName()
  const kind = parseAgentInstanceId(source)?.kind
  const name = nameOf(source)
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="gap-0 overflow-hidden p-0 sm:max-w-md">
        <DialogHeader className="border-b p-4 pe-12">
          <DialogTitle>{t("title", { name })}</DialogTitle>
          <DialogDescription>{t("description", { name })}</DialogDescription>
        </DialogHeader>
        {kind ? (
          <Models kind={kind} source={source} onPicked={onPicked} />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function Models({
  kind,
  source,
  onPicked,
}: {
  kind: AgentType
  source: AgentInstanceId
  onPicked: (model: string) => void
}) {
  const { offered, read } = useSourceModels(kind, source)
  useEffect(() => read(), [read])
  return (
    <SourceModelList
      offered={offered}
      value={null}
      onPick={(model) => {
        if (model !== null) onPicked(model)
      }}
    />
  )
}
