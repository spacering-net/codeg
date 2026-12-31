"use client"

import { useCallback, useMemo, useRef, useState, type ReactNode } from "react"

import { AgentSignInDialog } from "@/components/agents/sign-in"
import { useSourceName } from "@/components/agents/source-picker"
import { FolderConnectionsDialog } from "@/components/conversations/folder-connections-dialog"
import {
  AddSourceDialog,
  type AddStart,
} from "@/components/settings/agents/sources"
import { ChangeKeyDialog } from "@/components/settings/agents/sources/change-key-dialog"
import type { AgentInstanceId, FoundSource } from "@/lib/agent-contract"
import { addFoundSource, updateSource } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"
import { refreshSources } from "@/stores/sources-store"

type OpenDialog =
  | { type: "add"; start?: AddStart }
  | { type: "sign_in"; id: AgentInstanceId }
  | { type: "key"; id: AgentInstanceId }
  | { type: "folder"; folderId: number }

/** What to do once it is fixed, with the source that can be used now. */
type Fixed = (id: AgentInstanceId) => void

export interface FixHandlers {
  onFixed: Fixed
  /** Closed without it, or it failed for `why`. */
  onGivenUp?: (why?: string) => void
}

export interface SourceFixes {
  /** Rendered by the surface itself, not by the card that opens them: the card
   *  may go while one is open. */
  dialogs: ReactNode
  /** A fix without a dialog is on its way. */
  busy: boolean
  add: (handlers: FixHandlers, start?: AddStart) => void
  /** What this computer is already set up with. */
  addFound: (which: FoundSource["which"], handlers: FixHandlers) => void
  signIn: (id: AgentInstanceId, handlers: FixHandlers) => void
  changeKey: (id: AgentInstanceId, handlers: FixHandlers) => void
  turnOn: (id: AgentInstanceId, handlers: FixHandlers) => void
  /** Uses it without asking from now on. */
  useAlways: (id: AgentInstanceId, handlers: FixHandlers) => void
  /** Which sources the folder uses. It says nothing back: a change shows in
   *  what can be used. */
  folder: (folderId: number) => void
}

/**
 * Making a source of `kind` usable from a conversation, with the dialogs its
 * settings have: signing in again, another key, turning it on, adding one.
 */
export function useSourceFixes(kind: AgentType): SourceFixes {
  const nameOf = useSourceName()
  const [dialog, setDialog] = useState<OpenDialog | null>(null)
  const [busy, setBusy] = useState(false)
  // Whom to tell about the one on its way; only the last one opened.
  const handlers = useRef<FixHandlers | null>(null)

  const open = useCallback((next: OpenDialog, tell: FixHandlers | null) => {
    handlers.current = tell
    setDialog(next)
  }, [])
  const fixed = useCallback((id: AgentInstanceId) => {
    const told = handlers.current
    handlers.current = null
    told?.onFixed(id)
  }, [])
  const close = useCallback(() => {
    const told = handlers.current
    handlers.current = null
    setDialog(null)
    told?.onGivenUp?.()
  }, [])

  /** One that needs no dialog: `run` answers the source to tell about. */
  const doIt = useCallback(
    async (
      tell: FixHandlers,
      run: () => Promise<AgentInstanceId>
    ): Promise<void> => {
      setBusy(true)
      try {
        const id = await run()
        await refreshSources(kind)
        tell.onFixed(id)
      } catch (failure) {
        tell.onGivenUp?.(toErrorMessage(failure))
      } finally {
        setBusy(false)
      }
    },
    [kind]
  )

  const actions = useMemo(
    () => ({
      add: (tell: FixHandlers, start?: AddStart) =>
        open({ type: "add", start }, tell),
      addFound: (which: FoundSource["which"], tell: FixHandlers) =>
        void doIt(tell, async () => (await addFoundSource(kind, which)).id),
      signIn: (id: AgentInstanceId, tell: FixHandlers) =>
        open({ type: "sign_in", id }, tell),
      changeKey: (id: AgentInstanceId, tell: FixHandlers) =>
        open({ type: "key", id }, tell),
      turnOn: (id: AgentInstanceId, tell: FixHandlers) =>
        void doIt(tell, async () => {
          await updateSource(id, { enabled: true })
          return id
        }),
      useAlways: (id: AgentInstanceId, tell: FixHandlers) =>
        void doIt(tell, async () => {
          await updateSource(id, { autoUse: true })
          return id
        }),
      folder: (folderId: number) => open({ type: "folder", folderId }, null),
    }),
    [doIt, kind, open]
  )

  const onOpenChange = (next: boolean) => {
    if (!next) close()
  }
  const dialogs =
    dialog === null ? null : dialog.type === "add" ? (
      <AddSourceDialog
        kind={kind}
        open
        start={dialog.start}
        onOpenChange={onOpenChange}
        onAdded={fixed}
      />
    ) : dialog.type === "sign_in" ? (
      <AgentSignInDialog
        instance={dialog.id}
        name={nameOf(dialog.id)}
        open
        onOpenChange={onOpenChange}
        onSucceeded={() => fixed(dialog.id)}
        closeWhenDone
      />
    ) : dialog.type === "key" ? (
      <ChangeKeyDialog
        id={dialog.id}
        open
        goesOn
        onOpenChange={onOpenChange}
        onSaved={() => fixed(dialog.id)}
      />
    ) : (
      <FolderConnectionsDialog folderId={dialog.folderId} onClose={close} />
    )

  return { dialogs, busy, ...actions }
}
