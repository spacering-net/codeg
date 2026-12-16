"use client"

// "Direct access" (the former Web service): the browser opens this
// computer's Codeg itself — on the local network, or through the user's own
// domain, reverse proxy or Tailscale — and gets in with the shared access
// token.
//
// Desktop: a switch starts and stops it; starting on every interface asks
// first (it puts the terminals and agents within reach of the network). The
// port and bind host are fixed while it listens. Served (codeg-server, or a
// browser on a desktop's direct access): the page is being carried by it,
// so there is nothing to switch, and its values are only shown.

import { useEffect, useState, type ReactNode } from "react"
import {
  AlertTriangle,
  Check,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  QrCode,
  RefreshCw,
  Wifi,
} from "lucide-react"
import { QRCodeSVG } from "qrcode.react"
import { useTranslations } from "next-intl"

import { SettingsError } from "@/components/shared/settings-section"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { useCopiedFlag } from "@/hooks/use-copied-flag"
import { openUrl } from "@/lib/platform"
import { copyTextToClipboard } from "@/lib/utils"
import { asWebServiceHost, isLoopbackHost } from "@/lib/web-service/hosts"

import { MethodCard, StatePill } from "./parts"
import {
  DEFAULT_DIRECT_ACCESS_PORT,
  parsePort,
  type DirectAccessController,
} from "./use-direct-access"

// Remembers which reachable address the user last chose to display/open.
// Keyed by host (IP) only, so the choice survives a port change.
const DISPLAY_HOST_STORAGE_KEY = "webService.displayHost"

function addressHost(address: string): string {
  try {
    return new URL(address).hostname
  } catch {
    return address
  }
}

// Tolerates environments where storage access throws (blocked cookies,
// private mode) — same posture as the write.
function readSavedDisplayHost(): string | null {
  if (typeof window === "undefined") return null
  try {
    return window.localStorage.getItem(DISPLAY_HOST_STORAGE_KEY)
  } catch {
    return null
  }
}

/**
 * Which reachable address to show and open: a still-listed prior choice,
 * else the remembered host, else the first entry. Display only — a wildcard
 * bind is reachable on every listed address, a loopback bind lists one.
 */
export function useSelectedAddress(addresses: string[]) {
  const [selected, setSelected] = useState<string | null>(null)
  const key = addresses.join("\n")

  useEffect(() => {
    const list = key ? key.split("\n") : []
    if (list.length === 0) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- the pick reads the remembered host from localStorage, so it stays after mount
      setSelected(null)
      return
    }
    setSelected((prev) => {
      if (prev && list.includes(prev)) return prev
      const savedHost = readSavedDisplayHost()
      const matched = savedHost
        ? list.find((addr) => addressHost(addr) === savedHost)
        : undefined
      return matched ?? list[0]
    })
  }, [key])

  const select = (address: string) => {
    setSelected(address)
    try {
      window.localStorage.setItem(
        DISPLAY_HOST_STORAGE_KEY,
        addressHost(address)
      )
    } catch {
      // The selection still applies for this session.
    }
  }

  return [selected ?? addresses[0] ?? null, select] as const
}

const ICON_BUTTON_CLASS =
  "inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full border border-input text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground disabled:cursor-not-allowed disabled:opacity-40"

function Field({
  label,
  hint,
  children,
}: {
  label: ReactNode
  hint?: ReactNode
  children: ReactNode
}) {
  return (
    <div className="grid gap-1.5 sm:grid-cols-[7rem_minmax(0,1fr)] sm:gap-3">
      <div className="text-xs font-medium text-muted-foreground sm:pt-2.5">
        {label}
      </div>
      <div className="min-w-0 space-y-1.5">
        {children}
        {hint ? (
          <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
        ) : null}
      </div>
    </div>
  )
}

function AddressBar({
  address,
  addresses,
  onSelect,
}: {
  address: string
  addresses: string[]
  onSelect: (address: string) => void
}) {
  const t = useTranslations("RemoteAccessSettings.direct")
  const [copied, markCopied] = useCopiedFlag()
  const [qrOpen, setQrOpen] = useState(false)

  return (
    <>
      <div className="flex items-center gap-2">
        {addresses.length > 1 ? (
          <Select value={address} onValueChange={onSelect}>
            <SelectTrigger className="min-w-0 flex-1 font-mono">
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="start">
              {addresses.map((addr) => (
                <SelectItem key={addr} value={addr} className="font-mono">
                  {addr}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        ) : (
          <div className="flex h-9 min-w-0 flex-1 items-center rounded-4xl border border-input bg-input/30 px-3">
            <code className="truncate text-sm select-all">{address}</code>
          </div>
        )}
        <button
          type="button"
          onClick={async () => {
            if (await copyTextToClipboard(address)) markCopied()
          }}
          className={ICON_BUTTON_CLASS}
          aria-label={t("copy")}
          title={t("copy")}
        >
          {copied ? (
            <Check className="h-4 w-4 text-green-500" />
          ) : (
            <Copy className="h-4 w-4" />
          )}
        </button>
        <button
          type="button"
          onClick={() => setQrOpen(true)}
          className={ICON_BUTTON_CLASS}
          aria-label={t("qrcode")}
          title={t("qrcode")}
        >
          <QrCode className="h-4 w-4" />
        </button>
        <button
          type="button"
          onClick={() => void openUrl(address)}
          className={ICON_BUTTON_CLASS}
          aria-label={t("open")}
          title={t("open")}
        >
          <ExternalLink className="h-4 w-4" />
        </button>
      </div>
      <Dialog open={qrOpen} onOpenChange={setQrOpen}>
        <DialogContent className="sm:max-w-xs">
          <DialogHeader>
            <DialogTitle>{t("qrcodeTitle")}</DialogTitle>
          </DialogHeader>
          <div className="flex flex-col items-center gap-4 py-2">
            <div className="rounded-lg bg-white p-3">
              <QRCodeSVG value={address} size={208} marginSize={0} />
            </div>
            <code className="text-center text-xs break-all text-muted-foreground select-all">
              {address}
            </code>
            <p className="text-center text-xs text-muted-foreground">
              {t("qrcodeHint")}
            </p>
          </div>
        </DialogContent>
      </Dialog>
    </>
  )
}

function TokenField({
  value,
  onChange,
  onRegenerate,
  regenerateDisabled,
}: {
  value: string
  /** Absent: the token is only shown (running, or served). */
  onChange?: (next: string) => void
  /** Absent: it cannot be replaced from here. */
  onRegenerate?: () => void
  regenerateDisabled?: boolean
}) {
  const t = useTranslations("RemoteAccessSettings.direct")
  const [copied, markCopied] = useCopiedFlag()
  const [revealed, setRevealed] = useState(false)

  return (
    <div className="flex items-center gap-2">
      <Input
        type={revealed ? "text" : "password"}
        aria-label={t("tokenLabel")}
        value={value}
        readOnly={!onChange}
        onChange={(e) => onChange?.(e.target.value)}
        placeholder={t("tokenPlaceholder")}
        spellCheck={false}
        autoComplete="off"
        className="min-w-0 flex-1 font-mono"
      />
      <button
        type="button"
        onClick={() => setRevealed((v) => !v)}
        className={ICON_BUTTON_CLASS}
        aria-label={revealed ? t("hide") : t("show")}
        title={revealed ? t("hide") : t("show")}
      >
        {revealed ? (
          <EyeOff className="h-4 w-4" />
        ) : (
          <Eye className="h-4 w-4" />
        )}
      </button>
      <button
        type="button"
        onClick={async () => {
          if (value && (await copyTextToClipboard(value))) markCopied()
        }}
        disabled={!value}
        className={ICON_BUTTON_CLASS}
        aria-label={t("copyToken")}
        title={t("copyToken")}
      >
        {copied ? (
          <Check className="h-4 w-4 text-green-500" />
        ) : (
          <Copy className="h-4 w-4" />
        )}
      </button>
      {onRegenerate ? (
        <button
          type="button"
          onClick={onRegenerate}
          disabled={regenerateDisabled}
          className={ICON_BUTTON_CLASS}
          aria-label={t("regenerate")}
          title={t("regenerate")}
        >
          <RefreshCw className="h-4 w-4" />
        </button>
      ) : null}
    </div>
  )
}

export function DirectAccessCard({
  direct,
  onRequestRotateToken,
}: {
  direct: DirectAccessController
  /** The page asks before dropping every browser on the old token. */
  onRequestRotateToken: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.direct")
  const served = direct.mode === "served"
  const status = direct.status
  const running = status !== null && status !== undefined
  const [address, selectAddress] = useSelectedAddress(status?.addresses ?? [])
  /** The network-wide start awaiting confirmation (`host:port`). */
  const [pending, setPending] = useState<string | null>(null)

  const portProbe = direct.portProbe
  const staleBanner =
    !served &&
    !running &&
    portProbe !== null &&
    (portProbe.state === "occupied" || portProbe.state === "unknown")

  let state: ReactNode = null
  if (running) {
    state = <StatePill tone="ok">{t("running")}</StatePill>
  } else if (!served && (staleBanner || direct.error)) {
    state = <StatePill tone="warn">{t("notRunning")}</StatePill>
  }

  const toggle = (on: boolean) => {
    direct.clearError()
    if (!on) {
      void direct.stop()
      return
    }
    if (isLoopbackHost(direct.host)) {
      void direct.start()
      return
    }
    const port = parsePort(direct.port) ?? DEFAULT_DIRECT_ACCESS_PORT
    setPending(`${direct.host}:${port}`)
  }

  const control = served ? (
    <StatePill tone="ok">{t("viaThis")}</StatePill>
  ) : (
    <Switch
      checked={running}
      disabled={direct.busy || status === undefined}
      onCheckedChange={toggle}
      aria-label={t("switchLabel")}
    />
  )

  const addressField =
    running && address ? (
      <Field
        label={t("addressLabel")}
        hint={status.addresses.length > 1 ? t("addressSwitchHint") : null}
      >
        <AddressBar
          address={address}
          addresses={status.addresses}
          onSelect={selectAddress}
        />
      </Field>
    ) : null

  // A browser signed in with its own device token is not shown the shared
  // token (it would let anyone holding this browser add more devices).
  const tokenField = direct.tokenHidden ? (
    <Field label={t("tokenLabel")}>
      <p className="pt-2 text-sm text-muted-foreground">
        {t("tokenOnComputer")}
      </p>
    </Field>
  ) : (
    <Field label={t("tokenLabel")} hint={t("tokenHint")}>
      <TokenField
        value={direct.token}
        onChange={served || running ? undefined : direct.setToken}
        onRegenerate={served ? undefined : onRequestRotateToken}
        regenerateDisabled={direct.busy}
      />
    </Field>
  )

  let body: ReactNode
  if (served) {
    body = status ? (
      <>
        {addressField}
        {tokenField}
        <Field label={t("listen")} hint={t("listenServerHint")}>
          <code className="block pt-2 text-sm text-muted-foreground">
            {status.bindHost}:{status.port}
          </code>
        </Field>
      </>
    ) : null
  } else if (status !== undefined) {
    body = (
      <>
        {staleBanner && portProbe ? (
          <div className="flex items-start gap-3 rounded-md border border-amber-500/40 bg-amber-500/10 p-3">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
            <div className="space-y-1 text-sm">
              <div className="font-medium text-amber-700 dark:text-amber-300">
                {portProbe.state === "occupied"
                  ? t("stalePortOccupiedTitle", { port: portProbe.port })
                  : t("stalePortUnknownTitle", { port: portProbe.port })}
              </div>
              <div className="text-muted-foreground">{t("stalePortHint")}</div>
            </div>
          </div>
        ) : null}
        {direct.error ? <SettingsError>{direct.error}</SettingsError> : null}
        {addressField}
        {tokenField}
        <Field
          label={t("port")}
          hint={running ? t("lockedWhileRunning") : null}
        >
          <Input
            type="number"
            aria-label={t("port")}
            value={direct.port}
            onChange={(e) => direct.setPort(e.target.value)}
            disabled={running || direct.busy}
            min={1024}
            max={65535}
            className="w-32 font-mono"
          />
        </Field>
        <Field
          label={t("bindHost")}
          hint={
            direct.host === "127.0.0.1"
              ? t("bindHostLocalHint")
              : t("bindHostAllHint")
          }
        >
          <Select
            value={direct.host}
            onValueChange={(next) => direct.setHost(asWebServiceHost(next))}
            disabled={running || direct.busy}
          >
            <SelectTrigger
              className="w-full max-w-sm"
              aria-label={t("bindHost")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="start">
              <SelectItem value="0.0.0.0">{t("bindHostAll")}</SelectItem>
              <SelectItem value="127.0.0.1">{t("bindHostLocal")}</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <Field label={t("autoStart")}>
          <div className="flex min-h-9 items-center gap-3">
            <Switch
              checked={direct.autoStart}
              onCheckedChange={direct.setAutoStart}
              aria-label={t("autoStart")}
            />
            <span className="text-xs text-muted-foreground">
              {t("autoStartHint")}
            </span>
          </div>
        </Field>
      </>
    )
  }

  return (
    <>
      <MethodCard
        icon={Wifi}
        title={t("title")}
        state={state}
        description={t("description")}
        tags={[t("tagLan"), t("tagDomain"), t("tagToken")]}
        control={control}
      >
        {body}
      </MethodCard>

      <AlertDialog
        open={pending !== null}
        onOpenChange={(next) => {
          if (!next) setPending(null)
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("confirmTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("confirmDescription", { address: pending ?? "" })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                setPending(null)
                void direct.start()
              }}
            >
              {t("confirmStart")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

/** The address a QR code or a chip should show for direct access: the
 *  first one off this machine, else the first. */
export function preferredDirectAddress(addresses: string[]): string | null {
  const remote = addresses.find((addr) => {
    const host = addressHost(addr)
    return !isLoopbackHost(host) && host !== "localhost"
  })
  return remote ?? addresses[0] ?? null
}
