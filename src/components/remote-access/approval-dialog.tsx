"use client"

/**
 * "A new device wants access": the Host's half of pairing through a relay.
 * The device and this dialog show the same six-digit verification code,
 * derived from the encrypted handshake; matching them is what tells the
 * person the device on the other end is theirs and not someone in between.
 *
 * The request expires on its own after five minutes (the backend denies it
 * then); the dialog cannot be dismissed any other way than by answering, so
 * a request is never left hanging behind a stray Esc. When no relay has room
 * for another device, allowing is impossible, and the dialog says so and
 * points at the device list instead; going there sets the request aside
 * (see `approval-host.tsx`) so the list can be used.
 */

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ShieldCheck, Smartphone, TriangleAlert } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { decideRelayApproval } from "@/lib/remote-access/api"
import type { RelayApprovalRequest } from "@/lib/remote-access/types"

import {
  formatCountdown,
  openRemoteAccessSettings,
  useSecondsLeft,
} from "./helpers"

/** `482913` → `482 913`: two groups read back more easily. */
export function formatSas(sas: string): string {
  return sas.length === 6 ? `${sas.slice(0, 3)} ${sas.slice(3)}` : sas
}

const strong = (chunks: ReactNode) => (
  <strong className="font-medium text-foreground">{chunks}</strong>
)

export function ApprovalDialog({
  request,
  queued,
  onDecided,
  onManageDevices,
}: {
  request: RelayApprovalRequest
  /** Further requests waiting behind this one. */
  queued: number
  /** The answer went through: show the next request, if any. */
  onDecided: (id: string) => void
  /** The person went to the device list to make room: set the request
   *  aside meanwhile. */
  onManageDevices: (id: string) => void
}) {
  const t = useTranslations("RemoteAccess.approval")
  const secondsLeft = useSecondsLeft(request.expiresAt)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const decide = async (allow: boolean) => {
    setBusy(true)
    setError(null)
    try {
      await decideRelayApproval(request.id, allow)
      onDecided(request.id)
    } catch (e) {
      // No online relay has room: the backend keeps the request pending.
      setError(
        extractAppCommandError(e)?.detail?.trim() === "no_capacity"
          ? t("noCapacity")
          : toErrorMessage(e)
      )
    } finally {
      setBusy(false)
    }
  }

  // Only an answer closes it (or the backend resolving the request).
  const keepOpen = (event: Event) => event.preventDefault()

  return (
    <Dialog open>
      <DialogContent
        showCloseButton={false}
        onEscapeKeyDown={keepOpen}
        onPointerDownOutside={keepOpen}
        onInteractOutside={keepOpen}
        className="sm:max-w-md"
      >
        <DialogHeader className="grid-cols-[auto_minmax(0,1fr)] items-start gap-x-3">
          <span className="row-span-2 grid size-9 place-items-center rounded-xl bg-muted">
            <Smartphone className="size-4" />
          </span>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription>
            {t.rich("description", {
              device: request.deviceName,
              relay: request.relayName,
              strong,
            })}
          </DialogDescription>
        </DialogHeader>

        <div className="grid gap-3">
          <div className="grid justify-items-center gap-1">
            <span className="text-xs text-muted-foreground">
              {t("codeLabel")}
            </span>
            <span
              data-testid="relay-approval-sas"
              className="font-mono text-4xl font-semibold tracking-[0.2em] tabular-nums"
            >
              {formatSas(request.sas)}
            </span>
            {request.userAgent && (
              <span
                className="max-w-full truncate text-2xs text-muted-foreground"
                title={request.userAgent}
              >
                {request.userAgent}
              </span>
            )}
          </div>
          <p className="text-center text-xs text-muted-foreground">
            {t("checkCode")}
          </p>
          {request.noCapacity ? (
            <div className="flex items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-3 text-xs">
              <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-amber-500" />
              <span>{t("noCapacity")}</span>
            </div>
          ) : (
            <div className="flex items-start gap-2 rounded-lg border bg-muted/30 p-3 text-xs">
              <ShieldCheck className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
              <span>{t("permission")}</span>
            </div>
          )}
          {error && (
            <p role="alert" className="text-xs break-words text-destructive">
              {t("decideFailed", { message: error })}
            </p>
          )}
        </div>

        <DialogFooter className="sm:items-center">
          <span className="text-xs text-muted-foreground sm:me-auto">
            {t("autoDeny", { time: formatCountdown(secondsLeft) })}
            {queued > 0 && ` · ${t("queued", { count: queued })}`}
          </span>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={() => void decide(false)}
          >
            {t("deny")}
          </Button>
          {request.noCapacity ? (
            <Button
              type="button"
              onClick={() => {
                onManageDevices(request.id)
                openRemoteAccessSettings()
              }}
            >
              {t("manageDevices")}
            </Button>
          ) : (
            <Button
              type="button"
              disabled={busy}
              onClick={() => void decide(true)}
            >
              {t("allow")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
