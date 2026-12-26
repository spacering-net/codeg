"use client"

import { useCallback, useMemo, useRef, useState, type ReactNode } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { AgentSignInDialog } from "@/components/agents/sign-in"
import { useSourceName } from "@/components/agents/source-picker"
import { FolderConnectionsDialog } from "@/components/conversations/folder-connections-dialog"
import {
  AddSourceDialog,
  type AddStart,
} from "@/components/settings/agents/sources"
import {
  filledIn,
  KeyFields,
} from "@/components/settings/agents/sources/key-fields"
import { ModelProviderDialog } from "@/components/settings/model-provider-dialog"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import type { AgentInstanceId, KeyForm } from "@/lib/agent-contract"
import { listModelProviders } from "@/lib/api/model-providers"
import { addFoundSource, getSourceEnv, updateSource } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { findSource } from "@/lib/source-label"
import type { AgentType, ModelProviderInfo } from "@/lib/types"
import { refreshSources, useSourcesStore } from "@/stores/sources-store"

type OpenDialog =
  | { type: "add"; start?: AddStart }
  | { type: "sign_in"; id: AgentInstanceId }
  | { type: "provider"; id: AgentInstanceId; provider: ModelProviderInfo }
  | { type: "key"; id: AgentInstanceId; form: KeyForm }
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
  addFound: (which: "own" | "login", handlers: FixHandlers) => void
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

  /** One that needs no dialog: `run` answers the source to tell about, or
   *  `null` when a dialog took over. */
  const doIt = useCallback(
    async (
      tell: FixHandlers,
      run: () => Promise<AgentInstanceId | null>
    ): Promise<void> => {
      setBusy(true)
      try {
        const id = await run()
        if (id === null) return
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
      addFound: (which: "own" | "login", tell: FixHandlers) =>
        void doIt(tell, async () => (await addFoundSource(kind, which)).id),
      signIn: (id: AgentInstanceId, tell: FixHandlers) =>
        open({ type: "sign_in", id }, tell),
      changeKey: (id: AgentInstanceId, tell: FixHandlers) =>
        void doIt(tell, async () => {
          const { kinds } = useSourcesStore.getState()
          const providerId = findSource(kinds, id)?.provider?.id
          const form = kinds?.find((entry) => entry.kind === kind)?.add.key
          if (providerId !== undefined) {
            const provider = (await listModelProviders()).find(
              (one) => one.id === providerId
            )
            if (provider) open({ type: "provider", id, provider }, tell)
          } else if (form) {
            open({ type: "key", id, form }, tell)
          }
          return null
        }),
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
      />
    ) : dialog.type === "provider" ? (
      <ModelProviderDialog
        provider={dialog.provider}
        open
        onOpenChange={onOpenChange}
        onSaved={() => fixed(dialog.id)}
      />
    ) : dialog.type === "key" ? (
      <ChangeKeyDialog
        id={dialog.id}
        name={nameOf(dialog.id)}
        form={dialog.form}
        onClose={close}
        onSaved={() => fixed(dialog.id)}
      />
    ) : (
      <FolderConnectionsDialog folderId={dialog.folderId} onClose={close} />
    )

  return { dialogs, busy, ...actions }
}

/** Another key for a source that has one of its agent's vendor. */
function ChangeKeyDialog({
  id,
  name,
  form,
  onClose,
  onSaved,
}: {
  id: AgentInstanceId
  name: string
  form: KeyForm
  onClose: () => void
  onSaved: () => void
}) {
  const t = useTranslations("StopCard.key")
  const [values, setValues] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const save = async () => {
    setBusy(true)
    setError(null)
    try {
      // The rest of its variables stay: saving replaces them all.
      const saved = await getSourceEnv(id)
      await updateSource(id, { env: { ...saved, ...filledIn(values) } })
      onSaved()
      onClose()
    } catch (failure) {
      setError(toErrorMessage(failure))
      setBusy(false)
    }
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose()
      }}
    >
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("title", { name })}</DialogTitle>
          <DialogDescription>{t("hint")}</DialogDescription>
        </DialogHeader>
        <form
          className="space-y-3"
          onSubmit={(event) => {
            event.preventDefault()
            void save()
          }}
        >
          <KeyFields
            form={{ env: form.env }}
            values={values}
            disabled={busy}
            autoFocus
            onChange={setValues}
          />
          {error ? (
            <p
              role="alert"
              className="text-xs wrap-break-word text-destructive"
            >
              {error}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              onClick={onClose}
            >
              {t("cancel")}
            </Button>
            <Button type="submit" disabled={busy || !values[form.env]?.trim()}>
              {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
              {t("save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
