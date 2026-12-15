"use client"

import { useCallback, useEffect, useState } from "react"
import { Loader2, RefreshCw, Search } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { SettingsSection } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  getConversationSearchIndexStatus,
  rebuildConversationSearchIndex,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { ConversationSearchIndexStatus } from "@/lib/types"

export function ConversationSearchSettingsSection() {
  const t = useTranslations("GeneralSettings")
  const [status, setStatus] = useState<ConversationSearchIndexStatus | null>(
    null
  )
  const [rebuilding, setRebuilding] = useState(false)

  const refreshStatus = useCallback(async () => {
    try {
      const next = await getConversationSearchIndexStatus()
      setStatus(next)
    } catch {
      // Non-fatal: keep last known status
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const next = await getConversationSearchIndexStatus()
        if (!cancelled) setStatus(next)
      } catch {
        // Non-fatal: keep last known status
      }
    })()
    return () => {
      cancelled = true
    }
  }, [])

  const shouldPoll =
    status != null &&
    (status.is_indexing ||
      status.indexed_conversations < status.total_conversations)

  useEffect(() => {
    if (!shouldPoll) return
    const timer = setInterval(() => {
      void refreshStatus()
    }, 2000)
    return () => clearInterval(timer)
  }, [shouldPoll, refreshStatus])

  const handleRebuild = useCallback(async () => {
    setRebuilding(true)
    try {
      const next = await rebuildConversationSearchIndex()
      setStatus(next)
      toast.success(t("searchIndexRebuildStarted"))
    } catch (err) {
      toast.error(t("searchIndexRebuildFailed", { error: toErrorMessage(err) }))
    } finally {
      setRebuilding(false)
    }
  }, [t])

  const statusText =
    status == null
      ? t("searchIndexLoading")
      : status.is_indexing ||
          status.indexed_conversations < status.total_conversations
        ? t("searchIndexIndexing", {
            indexed: status.indexed_conversations,
            total: status.total_conversations,
          })
        : t("searchIndexReady", {
            indexed: status.indexed_conversations,
            total: status.total_conversations,
            turns: status.indexed_turns,
          })

  return (
    <SettingsSection
      icon={Search}
      title={t("searchIndexTitle")}
      description={t("searchIndexDescription")}
      control={
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={rebuilding}
          onClick={() => void handleRebuild()}
        >
          {rebuilding || status?.is_indexing ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <RefreshCw className="h-3.5 w-3.5" />
          )}
          {t("searchIndexRebuild")}
        </Button>
      }
    >
      <p className="text-xs text-muted-foreground">{statusText}</p>
    </SettingsSection>
  )
}
