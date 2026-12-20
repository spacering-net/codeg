"use client"

/**
 * "Add this device?": the Host's half of pairing through a relay. The device
 * and this computer show the same six-digit verification code, derived from
 * the encrypted handshake; matching them is what tells the person the device
 * on the other end is theirs and not someone in between.
 *
 * A device signed in to this computer's SpaceRing account that chose this
 * computer from the account's list has nothing to compare either: SpaceRing
 * vouched for it. The person is told it comes from their account.
 *
 * Also the question for a device that scanned the direct-access QR code: it
 * presented the one-time code from it, so there is nothing to compare; the
 * person is told its name and the address it came from instead.
 *
 * Shown in two places with the same parts: inline in the "Add device" dialog
 * while it is open (`connect-device-dialog.tsx`), and otherwise as the
 * global dialog here (`approval-host.tsx`).
 *
 * The request expires on its own after five minutes (the backend denies it
 * then); neither can be dismissed any other way than by answering, so a
 * request is never left hanging behind a stray Esc. When no relay has room
 * for another device, allowing is impossible, and the dialog says so and
 * points at the device list instead; going there sets the request aside
 * (see `approval-queue.ts`) so the list can be used.
 */

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  TriangleAlert,
} from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useLooseT } from "@/components/settings/remote-access/parts"
import { knownRelayCommandErrorMessage } from "@/components/settings/remote-access/relay-text"
import { extractAppCommandError, isNotFoundError } from "@/lib/app-error"
import {
  decideDirectApproval,
  decideRelayApproval,
} from "@/lib/remote-access/api"
import { cn } from "@/lib/utils"

import type { PendingApproval } from "./approval-queue"

import {
  formatCountdown,
  openRemoteAccessSettings,
  useSecondsLeft,
} from "./helpers"
import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "./shared-token-confirm"

/** `482913` → `482 913`: two groups read back more easily. */
export function formatSas(sas: string): string {
  return sas.length === 6 ? `${sas.slice(0, 3)} ${sas.slice(3)}` : sas
}

/** The frame both device dialogs share ("Add device" and this one). */
export const DEVICE_DIALOG_CLASS = "gap-4 rounded-2xl p-[22px] sm:max-w-[600px]"

/** The bar across the bottom of a device dialog: status on the left,
 *  actions on the right. */
export function DialogFooterBar({
  className,
  children,
}: {
  className?: string
  children: ReactNode
}) {
  return (
    <div
      className={cn(
        "-mx-[22px] -mb-[22px] flex min-h-14 flex-wrap items-center gap-2 border-t px-[22px] py-3",
        className
      )}
    >
      {children}
    </div>
  )
}

/** The 196px square at the left of a device dialog's pane, and the column
 *  beside it. */
export function DevicePane({
  left,
  children,
  className,
}: {
  left: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <div className="flex flex-col gap-5 sm:flex-row">
      <div className="shrink-0 self-center sm:self-auto">{left}</div>
      <div className={cn("flex min-w-0 flex-1 flex-col", className)}>
        {children}
      </div>
    </div>
  )
}

/** The device asking, and the code to compare (through a relay) or where
 *  it asks from (direct access). */
export function ApprovalPane({ request }: { request: PendingApproval }) {
  const t = useTranslations("RemoteAccess.approval")
  if (request.kind === "direct" && request.adds) {
    // A device already let in asks to add its other way in for its phone.
    return (
      <DevicePane
        className="items-center justify-center gap-2.5 text-center"
        left={
          <div className="grid size-[196px] content-center justify-items-center gap-1.5 rounded-xl bg-muted p-3 text-center">
            <span className="mb-1 grid size-[52px] place-items-center rounded-xl bg-background text-muted-foreground">
              <Smartphone className="size-6" />
            </span>
            <span
              className="max-w-full truncate text-[13px] font-semibold"
              title={request.userAgent || undefined}
            >
              {request.deviceName}
            </span>
            <span className="max-w-full truncate text-[11px] text-muted-foreground">
              {t("addsKnownDevice")}
            </span>
          </div>
        }
      >
        <p
          data-testid="direct-approval-ask"
          className="text-[15px] font-semibold break-words"
        >
          {request.adds === "lan"
            ? t("addsLanAsk", { device: request.deviceName })
            : t("addsRelayAsk", { device: request.deviceName })}
        </p>
        {request.clientIp && (
          <p className="text-xs text-muted-foreground">
            {t.rich("directFrom", {
              address: request.clientIp,
              code: (chunks) => (
                <code className="font-mono text-foreground">{chunks}</code>
              ),
            })}
          </p>
        )}
        <p className="text-xs text-muted-foreground">{t("addsHint")}</p>
      </DevicePane>
    )
  }
  if (request.kind === "direct") {
    return (
      <DevicePane
        className="items-center justify-center gap-2.5 text-center"
        left={
          <div className="grid size-[196px] content-center justify-items-center gap-1.5 rounded-xl bg-muted p-3 text-center">
            <span className="mb-1 grid size-[52px] place-items-center rounded-xl bg-background text-muted-foreground">
              <Smartphone className="size-6" />
            </span>
            <span
              className="max-w-full truncate text-[13px] font-semibold"
              title={request.userAgent || undefined}
            >
              {request.deviceName}
            </span>
            <span className="max-w-full truncate text-[11px] text-muted-foreground">
              {t("viaDirect")}
            </span>
          </div>
        }
      >
        <p
          data-testid="direct-approval-ask"
          className="text-[15px] font-semibold break-words"
        >
          {t("directAsk", { device: request.deviceName })}
        </p>
        {request.clientIp && (
          <p className="text-xs text-muted-foreground">
            {t.rich("directFrom", {
              address: request.clientIp,
              code: (chunks) => (
                <code className="font-mono text-foreground">{chunks}</code>
              ),
            })}
          </p>
        )}
        <p className="text-xs text-muted-foreground">{t("directHint")}</p>
      </DevicePane>
    )
  }
  const deviceCard = (
    <div className="grid size-[196px] content-center justify-items-center gap-1.5 rounded-xl bg-muted p-3 text-center">
      <span className="mb-1 grid size-[52px] place-items-center rounded-xl bg-background text-muted-foreground">
        <Smartphone className="size-6" />
      </span>
      <span
        className="max-w-full truncate text-[13px] font-semibold"
        title={request.userAgent || undefined}
      >
        {request.deviceName}
      </span>
      <span className="max-w-full truncate text-[11px] text-muted-foreground">
        {t("via", { relay: request.relayName })}
      </span>
    </div>
  )
  if (request.source === "account" || !request.sas) {
    return (
      <DevicePane
        className="items-center justify-center gap-2.5 text-center"
        left={deviceCard}
      >
        <p
          data-testid="relay-approval-account"
          className="text-[15px] font-semibold break-words"
        >
          {t("accountAsk", { device: request.deviceName })}
        </p>
        <p className="text-xs text-muted-foreground">{t("accountHint")}</p>
      </DevicePane>
    )
  }
  return (
    <DevicePane
      className="items-center justify-center gap-2.5 text-center"
      left={deviceCard}
    >
      <p className="text-[13px] font-medium">{t("checkCode")}</p>
      <span
        data-testid="relay-approval-sas"
        className="w-full rounded-xl bg-muted p-3.5 font-mono text-[34px] font-semibold tracking-[6px] tabular-nums"
      >
        {formatSas(request.sas)}
      </span>
      <p className="text-xs text-muted-foreground">{t("matchHint")}</p>
    </DevicePane>
  )
}

/** Sends the answer; keeps the request up with the reason when it does not
 *  go through. Render `tokenDialog` next to the request: a browser signed
 *  in as a device confirms the answer with the access token. */
export function useApprovalDecision(
  request: PendingApproval,
  onDecided: (id: string, allowed: boolean) => void
) {
  const t = useTranslations("RemoteAccess.approval")
  const st = useLooseT()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const tokenConfirm = useSharedTokenConfirm()

  const decide = async (allow: boolean) => {
    setBusy(true)
    setError(null)
    try {
      await tokenConfirm.run((...o) =>
        request.kind === "direct"
          ? decideDirectApproval(request.id, allow, ...o)
          : decideRelayApproval(request.id, allow, ...o)
      )
      onDecided(request.id, allow)
    } catch (e) {
      // Asked for the access token and closed: still unanswered, nothing
      // went wrong.
      if (isSharedTokenCancel(e)) return
      // Already answered in another window, denied on its expiry, or the
      // device gave up: nothing left to answer here, so it just goes
      // (not as allowed — this answer did not count).
      if (isNotFoundError(e)) {
        onDecided(request.id, false)
        return
      }
      // No online relay has room: the backend keeps the request pending.
      // No room for another direct-access device: the device was told so.
      // Anything else in this page's words, never the backend's.
      const detail = extractAppCommandError(e)?.detail?.trim()
      setError(
        detail === "no_capacity"
          ? t("noCapacity")
          : detail === "direct_devices_full"
            ? t("directDevicesFull")
            : (knownRelayCommandErrorMessage(e, st) ?? t("answerFailed"))
      )
    } finally {
      setBusy(false)
    }
  }

  return { busy, error, decide, tokenDialog: tokenConfirm.dialog }
}

/** What allowing gives the device, why allowing is impossible right now,
 *  and a failed answer. */
export function ApprovalNotices({
  request,
  error,
}: {
  request: PendingApproval
  error: string | null
}) {
  const t = useTranslations("RemoteAccess.approval")
  return (
    <div className="grid gap-2">
      <div
        data-testid="relay-approval-scope"
        className="flex items-start gap-2 rounded-lg bg-muted px-2.5 py-2 text-xs text-muted-foreground"
      >
        <ShieldAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
        <span>{t("fullControl")}</span>
      </div>
      {request.kind === "relay" && request.noCapacity && (
        <div className="flex items-start gap-2 rounded-lg bg-amber-500/10 px-2.5 py-2 text-xs text-amber-700 dark:text-amber-400">
          <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
          <span>{t("noCapacity")}</span>
        </div>
      )}
      {error && (
        <p role="alert" className="text-xs break-words text-destructive">
          {t("decideFailed", { message: error })}
        </p>
      )}
    </div>
  )
}

/** The footer bar: the countdown to the automatic denial, then the answers
 *  (or the way to the device list when there is no room). */
export function ApprovalFooter({
  request,
  queued,
  busy,
  onDecide,
  onManageDevices,
}: {
  request: PendingApproval
  /** Further requests waiting behind this one. */
  queued: number
  busy: boolean
  onDecide: (allow: boolean) => void
  /** Before the Settings window opens with the device list. */
  onManageDevices: () => void
}) {
  const t = useTranslations("RemoteAccess.approval")
  const secondsLeft = useSecondsLeft(request.expiresAt)
  return (
    <DialogFooterBar>
      <span className="text-xs text-muted-foreground tabular-nums">
        {t("autoDeny", { time: formatCountdown(secondsLeft) })}
        {queued > 0 && ` · ${t("queued", { count: queued })}`}
      </span>
      <span className="grow" />
      <Button
        type="button"
        variant="outline"
        disabled={busy}
        onClick={() => onDecide(false)}
      >
        {t("deny")}
      </Button>
      {request.kind === "relay" && request.noCapacity ? (
        <Button
          type="button"
          onClick={() => {
            onManageDevices()
            openRemoteAccessSettings()
          }}
        >
          {t("manageDevices")}
        </Button>
      ) : (
        <Button type="button" disabled={busy} onClick={() => onDecide(true)}>
          <ShieldCheck />
          {t("allow")}
        </Button>
      )}
    </DialogFooterBar>
  )
}

/** Title and description of the question. */
export function ApprovalHeader() {
  const t = useTranslations("RemoteAccess.approval")
  return (
    <DialogHeader>
      <DialogTitle>{t("title")}</DialogTitle>
      <DialogDescription className="text-[13px]">
        {t("description")}
      </DialogDescription>
    </DialogHeader>
  )
}

export function ApprovalDialog({
  request,
  queued,
  onDecided,
  onManageDevices,
}: {
  request: PendingApproval
  /** Further requests waiting behind this one. */
  queued: number
  /** The answer went through: show the next request, if any. */
  onDecided: (id: string) => void
  /** The person went to the device list to make room: set the request
   *  aside meanwhile. */
  onManageDevices: (id: string) => void
}) {
  const { busy, error, decide, tokenDialog } = useApprovalDecision(
    request,
    onDecided
  )

  // Only an answer closes it (or the backend resolving the request).
  const keepOpen = (event: Event) => event.preventDefault()

  return (
    <>
      <Dialog open>
        <DialogContent
          showCloseButton={false}
          onEscapeKeyDown={keepOpen}
          onPointerDownOutside={keepOpen}
          onInteractOutside={keepOpen}
          className={DEVICE_DIALOG_CLASS}
        >
          <ApprovalHeader />
          <ApprovalPane request={request} />
          <ApprovalNotices request={request} error={error} />
          <ApprovalFooter
            request={request}
            queued={queued}
            busy={busy}
            onDecide={(allow) => void decide(allow)}
            onManageDevices={() => onManageDevices(request.id)}
          />
        </DialogContent>
      </Dialog>
      {tokenDialog}
    </>
  )
}
