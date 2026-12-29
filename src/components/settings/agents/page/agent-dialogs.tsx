"use client"

import { useCallback, useId, useMemo, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import { AddSourceDialog } from "@/components/settings/agents/sources"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import {
  AgentPageProvider,
  type AgentPage,
  type AgentsState,
} from "./use-agents"
import { isValidCustomVersion } from "./versions"
import { useOtherWays } from "./ways"

/** What a dialog is about; it is kept while the dialog closes. */
export interface DialogTarget<T> {
  value: T | null
  open: boolean
  /** Counts how often it was shown: a key for a dialog that starts afresh. */
  shown: number
  show: (value: T) => void
  onOpenChange: (open: boolean) => void
}

export function useDialogTarget<T>(): DialogTarget<T> {
  const [held, setHeld] = useState<{
    value: T | null
    open: boolean
    shown: number
  }>({ value: null, open: false, shown: 0 })
  const show = useCallback(
    (value: T) =>
      setHeld(({ shown }) => ({ value, open: true, shown: shown + 1 })),
    []
  )
  const onOpenChange = useCallback((open: boolean) => {
    if (!open) setHeld((now) => ({ ...now, open: false }))
  }, [])
  return { ...held, show, onOpenChange }
}

/** What the sections and editors of one agent work with; nothing once it is
 *  gone. */
export function AgentScope({
  agents,
  agentType,
  children,
}: {
  agents: AgentsState
  agentType: AgentType
  children: ReactNode
}) {
  const agent = agents.agents.find((one) => one.agent_type === agentType)
  const { refresh, replaceEnv, save, write, writeConfig, writeEnv } = agents
  const page = useMemo<AgentPage | null>(
    () =>
      agent
        ? {
            agent,
            refresh,
            replaceEnv,
            save,
            write,
            writeConfig,
            writeEnv,
          }
        : null,
    [agent, refresh, replaceEnv, save, write, writeConfig, writeEnv]
  )
  return page ? (
    <AgentPageProvider value={page}>{children}</AgentPageProvider>
  ) : null
}

/** "Add connection", opened from an agent's row. It stays while one of the
 *  agent's own ways, picked in it, is open. */
export function ConnectDialog({ kind }: { kind: AgentType }) {
  const [open, setOpen] = useState(true)
  const { ways, editor } = useOtherWays()
  return (
    <>
      <AddSourceDialog
        kind={kind}
        open={open}
        onOpenChange={setOpen}
        onOpenOther={ways}
      />
      {editor}
    </>
  )
}

/** Which version to install; mounted while it is asked. */
export function InstallVersionDialog({
  agent,
  onInstall,
  onClose,
}: {
  agent: AcpAgentInfo
  onInstall: (version: string) => void
  onClose: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const id = useId()
  const [version, setVersion] = useState("")
  const typed = version.trim()
  const invalid = typed !== "" && !isValidCustomVersion(typed)
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="sm:max-w-md">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault()
            event.stopPropagation()
            if (!isValidCustomVersion(typed)) return
            onInstall(typed)
            onClose()
          }}
        >
          <DialogHeader>
            <DialogTitle>
              {t("dialogs.customInstallTitle", { name: agent.name })}
            </DialogTitle>
            <DialogDescription>
              {t("dialogs.customInstallDescription")}
            </DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor={id}>{t("dialogs.customInstallVersionLabel")}</Label>
            <Input
              id={id}
              autoFocus
              value={version}
              placeholder="1.2.3"
              autoComplete="off"
              spellCheck={false}
              aria-invalid={invalid}
              aria-describedby={invalid ? `${id}-problem` : undefined}
              onChange={(event) => setVersion(event.target.value)}
            />
            {invalid ? (
              <p id={`${id}-problem`} className="text-xs text-destructive">
                {t("dialogs.customInstallInvalid")}
              </p>
            ) : null}
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose}>
              {t("actions.cancel")}
            </Button>
            <Button type="submit" disabled={!isValidCustomVersion(typed)}>
              {t("dialogs.customInstallSubmit")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
