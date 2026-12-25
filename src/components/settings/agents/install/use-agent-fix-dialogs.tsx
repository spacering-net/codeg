"use client"

import { useCallback, useState, type ReactNode } from "react"

import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"

import { AgentInstallDialog } from "./agent-install-dialog"
import { ChooseBinaryDialog } from "./choose-binary-dialog"

export interface AgentFixDialogsOptions {
  /**
   * The snapshots the dialogs' own requests return (an install starting, a
   * chosen binary), for a list kept elsewhere. Later changes arrive through
   * the readiness event as usual.
   */
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

export interface AgentFixDialogs {
  /**
   * Opens the dialog for `fix` and returns `true` for the fixes that explain
   * themselves first (`install`, `choose_binary`); `false` for every other
   * fix, which the caller applies as before.
   */
  handle: (instance: AgentInstanceId, fix: ReadinessFix) => boolean
  /** The dialogs; render them once, next to whatever calls `handle`. */
  dialogs: ReactNode
}

interface Target {
  kind: "install" | "choose_binary"
  instance: AgentInstanceId
  open: boolean
}

/**
 * The install and "Choose an installed binary…" dialogs for any readiness
 * row: the agent guide, onboarding, the settings page and the composer all
 * open them through this, so each is written once.
 */
export function useAgentFixDialogs({
  onSnapshot,
}: AgentFixDialogsOptions = {}): AgentFixDialogs {
  const [target, setTarget] = useState<Target | null>(null)

  const handle = useCallback(
    (instance: AgentInstanceId, fix: ReadinessFix): boolean => {
      if (fix !== "install" && fix !== "choose_binary") return false
      setTarget({ kind: fix, instance, open: true })
      return true
    },
    []
  )

  // Kept mounted, closed, so the dialog can animate out.
  const onOpenChange = useCallback((open: boolean) => {
    if (open) return
    setTarget((prev) => prev && { ...prev, open: false })
  }, [])

  // A failed install's "Choose an installed binary…" swaps the dialogs.
  const chooseBinary = useCallback(() => {
    setTarget((prev) => prev && { ...prev, kind: "choose_binary", open: true })
  }, [])

  let dialogs: ReactNode = null
  if (target?.kind === "install") {
    dialogs = (
      <AgentInstallDialog
        instance={target.instance}
        open={target.open}
        onOpenChange={onOpenChange}
        onChooseBinary={chooseBinary}
        onSnapshot={onSnapshot}
      />
    )
  } else if (target?.kind === "choose_binary") {
    dialogs = (
      <ChooseBinaryDialog
        instance={target.instance}
        open={target.open}
        onOpenChange={onOpenChange}
        onSnapshot={onSnapshot}
      />
    )
  }

  return { handle, dialogs }
}
