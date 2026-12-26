"use client"

/**
 * "Reconnect" for the connection held under one key, wherever it is offered:
 * the composer's connection popover, and a notice about a stop the agent
 * hasn't answered.
 */

import { useCallback, useState } from "react"
import { RefreshCw } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { cn } from "@/lib/utils"

export interface ReconnectControl {
  pending: boolean
  start: () => void
}

/** Reconnects the connection at `contextKey`; `pending` until it is back. */
export function useReconnect(contextKey: string | null): ReconnectControl {
  const { reconnect } = useAcpActions()
  const [pending, setPending] = useState(false)
  const start = useCallback(() => {
    if (!contextKey) return
    setPending(true)
    void reconnect(contextKey)
      .catch(() => {
        // connect() notifies its own failures (with the agent-settings
        // action); the status icon flipping to `error` is the local signal.
      })
      .finally(() => setPending(false))
  }, [reconnect, contextKey])
  return { pending, start }
}

export function ReconnectButton({
  control,
  disabled = false,
  className,
}: {
  control: ReconnectControl
  disabled?: boolean
  className?: string
}) {
  const t = useTranslations("Folder.statusBar.connection")
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className={className}
      disabled={disabled || control.pending}
      onClick={control.start}
    >
      <RefreshCw className={cn(control.pending && "animate-spin")} />
      {control.pending ? t("reconnecting") : t("reconnect")}
    </Button>
  )
}

/** What a reconnect costs while the agent is at work. */
export function ReconnectInterrupts() {
  const t = useTranslations("Folder.statusBar.connection")
  return (
    <p className="text-2xs leading-snug text-amber-600 dark:text-amber-500">
      {t("reconnectInterrupts")}
    </p>
  )
}
