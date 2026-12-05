"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { workTaskGeneratePrText, workTaskGeneratePrTextCancel } from "@/lib/api"
import {
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import type { GeneratedPrText } from "@/lib/types"
import { randomUUID } from "@/lib/utils"

export interface PrTextGenerationInput {
  /** The run the dialog shows. */
  expectRunSeq: number | null
  /** The issues ticked, while the task's closing list is not fixed yet. */
  closes: number[] | null
  /** The delivery will commit the worktree's leftovers too. */
  includeUncommitted: boolean
  draft: boolean
  /** What the dialog holds now: the agent's hints. */
  title: string
  body: string
}

export interface PrTextGeneration {
  generating: boolean
  /** Whole seconds the running generation has taken so far. */
  elapsedSeconds: number
  /**
   * Generate a title and description. Resolves with them, or with `null`
   * when the generation was stopped, overtaken by another task, or failed —
   * a failure has already been reported by then.
   */
  generate: (input: PrTextGenerationInput) => Promise<GeneratedPrText | null>
  /** Stop the running generation. An answer that still arrives is dropped. */
  stop: () => void
  settingsOpen: boolean
  setSettingsOpen: (open: boolean) => void
}

/**
 * The ✨ button's state in a task's delivery dialog: at most one generation
 * at a time, stopped — never just abandoned — when the dialog moves to
 * another task or closes, so no agent keeps writing for a dialog nobody is
 * looking at.
 */
export function usePrTextGeneration(
  taskId: number | null,
  open: boolean
): PrTextGeneration {
  const t = useTranslations("PrTextGeneration")
  const [generating, setGenerating] = useState(false)
  const [startedAt, setStartedAt] = useState<number | null>(null)
  const [now, setNow] = useState(() => Date.now())
  const [settingsOpen, setSettingsOpen] = useState(false)
  // The request whose answer the dialog is waiting for; anything else that
  // arrives is stale.
  const activeRef = useRef<string | null>(null)

  const stop = useCallback(() => {
    const requestId = activeRef.current
    if (!requestId) return
    activeRef.current = null
    setGenerating(false)
    setStartedAt(null)
    void workTaskGeneratePrTextCancel(requestId).catch(() => {})
  }, [])

  // Another task, a closed dialog or an unmount ends the run.
  useEffect(() => stop, [stop, taskId, open])

  useEffect(() => {
    if (startedAt === null) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [startedAt])

  const generate = useCallback(
    async (input: PrTextGenerationInput): Promise<GeneratedPrText | null> => {
      if (taskId == null || activeRef.current) return null
      const requestId = randomUUID()
      activeRef.current = requestId
      const start = Date.now()
      setNow(start)
      setStartedAt(start)
      setGenerating(true)
      const settle = () => {
        if (activeRef.current !== requestId) return false
        activeRef.current = null
        setGenerating(false)
        setStartedAt(null)
        return true
      }
      try {
        const result = await workTaskGeneratePrText({
          requestId,
          taskId,
          expectRunSeq: input.expectRunSeq,
          closes: input.closes,
          includeUncommitted: input.includeUncommitted,
          draft: input.draft,
          titleHint: input.title.trim() ? input.title : null,
          bodyHint: input.body.trim() ? input.body : null,
        })
        return settle() ? result : null
      } catch (error) {
        if (!settle()) return null
        toast.error(t("toasts.failed"), {
          // The backend names its own errors with keys of this namespace.
          description: toLocalizedErrorMessage(
            error,
            t as unknown as AppErrorTranslator
          ),
          action: {
            label: t("toasts.openSettings"),
            onClick: () => setSettingsOpen(true),
          },
        })
        return null
      }
    },
    [t, taskId]
  )

  const elapsedSeconds =
    startedAt === null ? 0 : Math.max(0, Math.floor((now - startedAt) / 1000))

  return {
    generating,
    elapsedSeconds,
    generate,
    stop,
    settingsOpen,
    setSettingsOpen,
  }
}
