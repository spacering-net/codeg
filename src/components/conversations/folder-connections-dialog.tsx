"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { SourceName, useSourceBadge } from "@/components/agents/source-picker"
import { Badge } from "@/components/ui/badge"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { getFolder, setFolderSourceLimits } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { sourceLabel } from "@/lib/source-label"
import type { AgentType, FolderDetail } from "@/lib/types"
import { useSources } from "@/stores/sources-store"

import {
  allOf,
  limitedAgents,
  withLimit,
  withTick,
  type LimitedAgent,
  type SourceLimits,
} from "./folder-connections"

/** The folder the limits of `folderId` are kept on: a worktree has its
 *  repository's. */
async function readLimitedFolder(folderId: number): Promise<FolderDetail> {
  const folder = await getFolder(folderId)
  return folder.parent_id === null ? folder : getFolder(folder.parent_id)
}

/**
 * Which connections a folder uses, agent by agent: any, or only the ones
 * ticked. Each change is saved as it is made.
 */
export function FolderConnectionsDialog({
  folderId,
  onClose,
}: {
  folderId: number
  onClose: () => void
}) {
  const t = useTranslations("Folder.sidebar.folderConnections")
  const tLabel = useTranslations("Sources.label")
  const { kinds, error: sourcesError } = useSources()
  const [folder, setFolder] = useState<FolderDetail | null>(null)
  const [folderError, setFolderError] = useState<string | null>(null)
  // As just set, on top of what is stored until that is known.
  const [wanted, setWanted] = useState<SourceLimits>({})

  useEffect(() => {
    let cancelled = false
    readLimitedFolder(folderId).then(
      (read) => {
        if (!cancelled) setFolder(read)
      },
      (error) => {
        if (!cancelled) setFolderError(toErrorMessage(error))
      }
    )
    return () => {
      cancelled = true
    }
  }, [folderId])

  const agents = useMemo(
    () =>
      kinds && folder
        ? limitedAgents(
            kinds,
            { ...folder.source_limits, ...wanted },
            (kind, source) => sourceLabel(source, getAgentLabel(kind), tLabel)
          )
        : null,
    [folder, kinds, tLabel, wanted]
  )

  // The agents a change is being saved for, each with the newest one made
  // meanwhile. Two on their way at once could be stored in the wrong order.
  const saving = useRef(new Map<AgentType, AgentInstanceId[] | null>())
  const setLimit = async (kind: AgentType, ids: AgentInstanceId[]) => {
    if (!folder) return
    setWanted((held) => ({ ...held, [kind]: ids }))
    if (saving.current.has(kind)) {
      saving.current.set(kind, ids)
      return
    }
    /** Takes `kind`'s limit from what is stored; the others' may be newer
     *  here. */
    const take = ({ source_limits }: FolderDetail) =>
      setFolder((held) => {
        if (!held) return held
        const stored = source_limits?.[kind] ?? []
        const limits = withLimit(held.source_limits ?? {}, kind, stored)
        return { ...held, source_limits: limits }
      })
    let next: AgentInstanceId[] | null = ids
    while (next) {
      saving.current.set(kind, null)
      try {
        take(await setFolderSourceLimits(folder.id, kind, next))
      } catch (error) {
        // One made meanwhile is tried in its place.
        if (!saving.current.get(kind)) {
          toast.error(t("saveFailed", { message: toErrorMessage(error) }))
          await getFolder(folder.id).then(take, () => {})
        }
      }
      next = saving.current.get(kind) ?? null
    }
    saving.current.delete(kind)
    setWanted((held) => {
      const rest = { ...held }
      delete rest[kind]
      return rest
    })
  }

  const error = folder ? (kinds ? null : sourcesError) : folderError
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription>{t("description")}</DialogDescription>
        </DialogHeader>
        {error ? (
          <p role="alert" className="text-sm text-destructive">
            {t("loadFailed", { message: error })}
          </p>
        ) : agents === null ? (
          <Loader2
            role="status"
            aria-label={t("loading")}
            className="mx-auto size-4 animate-spin text-muted-foreground"
          />
        ) : agents.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t("nothing")}</p>
        ) : (
          <div className="-mx-1 flex min-h-0 flex-col gap-5 overflow-y-auto px-1 py-1">
            {agents.map((agent) => (
              <AgentLimit
                key={agent.kind}
                agent={agent}
                onChange={(ids) => void setLimit(agent.kind, ids)}
              />
            ))}
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}

function AgentLimit({
  agent,
  onChange,
}: {
  agent: LimitedAgent
  onChange: (ids: AgentInstanceId[]) => void
}) {
  const t = useTranslations("Folder.sidebar.folderConnections")
  const badgeOf = useSourceBadge()
  const { kind, options, allowed } = agent
  const name = getAgentLabel(kind)
  return (
    <section
      role="group"
      aria-label={name}
      data-folder-connections={kind}
      className="flex flex-col gap-2"
    >
      <div className="flex items-center gap-2">
        <AgentIcon agentType={kind} className="size-4 shrink-0" />
        <span className="min-w-0 flex-1 truncate text-sm font-medium">
          {name}
        </span>
        <Select
          value={allowed ? "ticked" : "any"}
          onValueChange={(next) => onChange(next === "any" ? [] : allOf(agent))}
        >
          <SelectTrigger size="sm" className="w-44 shrink-0" aria-label={name}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper" align="end">
            <SelectItem value="any">{t("any")}</SelectItem>
            <SelectItem value="ticked">{t("ticked")}</SelectItem>
          </SelectContent>
        </Select>
      </div>
      {allowed ? (
        <ul className="flex flex-col gap-0.5 ps-6">
          {options.map((option) => {
            const ticked = allowed.includes(option.id)
            const badge = badgeOf(option)
            return (
              <li key={option.id}>
                <label className="flex cursor-pointer items-center gap-2 py-1 text-sm">
                  <Checkbox
                    checked={ticked}
                    // None ticked would lift the limit.
                    disabled={ticked && allowed.length === 1}
                    onCheckedChange={(checked) =>
                      onChange(withTick(agent, option.id, checked === true))
                    }
                    aria-label={option.name}
                  />
                  <SourceName
                    name={option.name}
                    color={option.color}
                    className="flex-1"
                  />
                  {badge ? <Badge variant="secondary">{badge}</Badge> : null}
                </label>
              </li>
            )
          })}
        </ul>
      ) : null}
    </section>
  )
}
