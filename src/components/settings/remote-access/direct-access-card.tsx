"use client"

// The "Direct access" row (the former Web service): the browser opens this
// computer's Codeg itself — on the local network, or through the user's own
// domain, reverse proxy or Tailscale — and gets in with the shared access
// token.
//
// Desktop: a switch starts and stops it; starting on every interface asks
// first (it puts the terminals and agents within reach of the network). The
// port and bind host are fixed while it listens. Whatever the switch is left
// at, Codeg comes back to at its next start. Served (codeg-server, or a
// browser on a desktop's direct access): the page is being carried by it, so
// there is nothing to switch, and its values are only shown.

import { useEffect, useState, type ReactNode } from "react"
import {
  Check,
  ChevronDown,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  RefreshCw,
  Wifi,
} from "lucide-react"
import { useTranslations } from "next-intl"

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
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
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

import {
  ExpandButton,
  IconBox,
  ItemRow,
  Pill,
  Slot,
  StatusDot,
  SubRow,
  SubRows,
  WARN_TEXT,
} from "./parts"
import { hostOf } from "./relay-text"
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

/** The first address off this machine, else the first: the one another
 *  device can use. */
function preferredAddress(addresses: string[]): string | null {
  const remote = addresses.find((addr) => {
    const host = addressHost(addr)
    return !isLoopbackHost(host) && host !== "localhost"
  })
  return remote ?? addresses[0] ?? null
}

/**
 * Which reachable address to show and open: a still-listed prior choice,
 * else the remembered host, else the first one off this machine. Display
 * only — a wildcard bind is reachable on every listed address, a loopback
 * bind lists one.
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
      return matched ?? preferredAddress(list)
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

  return [selected ?? preferredAddress(addresses), select] as const
}

/** The 20px icon buttons beside the address in the row's line. */
const MINI_BUTTON = "size-5 text-muted-foreground [&_svg]:size-3"
/** The 24px icon buttons inside the token field. */
const FIELD_BUTTON = "size-6 text-muted-foreground [&_svg]:size-3.5"

/** The address in the row's line — a menu of the others when there are
 *  several — with copy and open beside it. */
function AddressLine({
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

  return (
    <>
      <StatusDot tone="ok" />
      {addresses.length > 1 ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              className="inline-flex min-w-0 items-center gap-0.5 rounded hover:text-foreground"
              aria-label={t("addressSwitch")}
              title={t("addressSwitchHint")}
            >
              <code className="truncate">{hostOf(address)}</code>
              <ChevronDown className="size-3 shrink-0" aria-hidden="true" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start">
            <DropdownMenuRadioGroup value={address} onValueChange={onSelect}>
              {addresses.map((addr) => (
                <DropdownMenuRadioItem
                  key={addr}
                  value={addr}
                  className="font-mono text-xs"
                >
                  {addr}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : (
        <code className="truncate">{hostOf(address)}</code>
      )}
      <span className="inline-flex items-center">
        <Button
          size="icon-xs"
          variant="ghost"
          className={MINI_BUTTON}
          aria-label={t("copy")}
          title={t("copy")}
          onClick={async () => {
            if (await copyTextToClipboard(address)) markCopied()
          }}
        >
          {copied ? <Check className="text-emerald-500" /> : <Copy />}
        </Button>
        <Button
          size="icon-xs"
          variant="ghost"
          className={MINI_BUTTON}
          aria-label={t("open")}
          title={t("open")}
          onClick={() => void openUrl(address)}
        >
          <ExternalLink />
        </Button>
      </span>
    </>
  )
}

/** The access token as one field: masked text, show/hide, copy, and —
 *  past a hairline — regenerate. */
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
    <div className="flex h-[30px] w-60 items-center gap-0.5 rounded-4xl border border-input bg-background pr-1 pl-3 max-sm:flex-1">
      <input
        type={revealed ? "text" : "password"}
        aria-label={t("tokenLabel")}
        value={value}
        readOnly={!onChange}
        onChange={(e) => onChange?.(e.target.value)}
        placeholder={t("tokenPlaceholder")}
        spellCheck={false}
        autoComplete="off"
        className="min-w-0 flex-1 bg-transparent font-mono text-xs tracking-wider text-muted-foreground outline-none placeholder:tracking-normal"
      />
      <Button
        size="icon-xs"
        variant="ghost"
        className={FIELD_BUTTON}
        aria-label={revealed ? t("hide") : t("show")}
        title={revealed ? t("hide") : t("show")}
        onClick={() => setRevealed((v) => !v)}
      >
        {revealed ? <EyeOff /> : <Eye />}
      </Button>
      <Button
        size="icon-xs"
        variant="ghost"
        className={FIELD_BUTTON}
        aria-label={t("copyToken")}
        title={t("copyToken")}
        disabled={!value}
        onClick={async () => {
          if (value && (await copyTextToClipboard(value))) markCopied()
        }}
      >
        {copied ? <Check className="text-emerald-500" /> : <Copy />}
      </Button>
      {onRegenerate ? (
        <>
          <span aria-hidden="true" className="mx-0.5 h-3.5 w-px bg-border" />
          <Button
            size="icon-xs"
            variant="ghost"
            className={FIELD_BUTTON}
            aria-label={t("regenerate")}
            title={t("regenerateHint")}
            disabled={regenerateDisabled}
            onClick={onRegenerate}
          >
            <RefreshCw />
          </Button>
        </>
      ) : null}
    </div>
  )
}

/**
 * Turning direct access on or off. On, listening on every interface asks
 * first; the dialog is the caller's to mount.
 */
export function useDirectToggle(direct: DirectAccessController): {
  toggle: (on: boolean) => void
  dialog: ReactNode
} {
  const t = useTranslations("RemoteAccessSettings.direct")
  /** The network-wide start awaiting confirmation (`host:port`). */
  const [pending, setPending] = useState<string | null>(null)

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

  const dialog = (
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
  )

  return { toggle, dialog }
}

export function DirectAccessRow({
  direct,
  onToggle,
  onRequestRotateToken,
}: {
  direct: DirectAccessController
  onToggle: (on: boolean) => void
  /** The page asks before dropping every browser on the old token. */
  onRequestRotateToken: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.direct")
  const served = direct.mode === "served"
  const status = direct.status
  const running = status !== null && status !== undefined
  const [address, selectAddress] = useSelectedAddress(status?.addresses ?? [])
  const [open, setOpen] = useState(false)

  const portProbe = direct.portProbe
  const portBusy =
    !served &&
    !running &&
    portProbe !== null &&
    (portProbe.state === "occupied" || portProbe.state === "unknown")

  let line: ReactNode = null
  if (!served && direct.error) {
    line = (
      <>
        <StatusDot tone="warn" />
        <span className={WARN_TEXT}>{direct.error}</span>
      </>
    )
  } else if (running && address) {
    line = (
      <AddressLine
        address={address}
        addresses={status.addresses}
        onSelect={selectAddress}
      />
    )
  } else if (served) {
    // Carrying this page, whether or not its status could be read.
    line = (
      <>
        <StatusDot tone="ok" />
        <span>{t("onLine")}</span>
      </>
    )
  } else if (portBusy && portProbe) {
    line = (
      <>
        <StatusDot tone="warn" />
        <span className={WARN_TEXT}>
          {portProbe.state === "occupied"
            ? t("stalePortOccupiedTitle", { port: portProbe.port })
            : t("stalePortUnknownTitle", { port: portProbe.port })}
        </span>
      </>
    )
  } else if (status === null) {
    line = (
      <>
        <StatusDot tone="off" />
        <span>{t("offLine")}</span>
      </>
    )
  }

  // A browser signed in with its own device token is not shown the shared
  // token (it would let anyone holding this browser add more devices).
  const tokenRow = (
    <SubRow
      label={t("tokenLabel")}
      hint={direct.tokenHidden ? t("tokenOnComputer") : t("tokenHint")}
    >
      {direct.tokenHidden ? null : (
        <TokenField
          value={direct.token}
          onChange={served || running ? undefined : direct.setToken}
          onRegenerate={served ? undefined : onRequestRotateToken}
          regenerateDisabled={direct.busy}
        />
      )}
    </SubRow>
  )

  let detail: ReactNode = null
  if (open && served) {
    detail = status ? (
      <SubRows>
        {tokenRow}
        <SubRow label={t("listen")} hint={t("listenServerHint")}>
          <code className="w-60 text-right text-xs text-muted-foreground max-sm:flex-1 max-sm:text-left">
            {status.bindHost}:{status.port}
          </code>
        </SubRow>
      </SubRows>
    ) : null
  } else if (open && status !== undefined) {
    detail = (
      <SubRows>
        {tokenRow}
        <SubRow
          label={t("port")}
          hint={
            running
              ? t("lockedWhileRunning")
              : portBusy
                ? t("stalePortHint")
                : t("portDefault", { port: DEFAULT_DIRECT_ACCESS_PORT })
          }
        >
          <Input
            type="number"
            aria-label={t("port")}
            value={direct.port}
            onChange={(e) => direct.setPort(e.target.value)}
            disabled={running || direct.busy}
            min={1024}
            max={65535}
            className="h-[30px] w-60 font-mono text-[12.5px] max-sm:flex-1"
          />
        </SubRow>
        <SubRow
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
              size="sm"
              className="h-[30px] w-60 text-[12.5px] max-sm:flex-1"
              aria-label={t("bindHost")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="end">
              <SelectItem value="0.0.0.0">{t("bindHostAll")}</SelectItem>
              <SelectItem value="127.0.0.1">{t("bindHostLocal")}</SelectItem>
            </SelectContent>
          </Select>
        </SubRow>
      </SubRows>
    )
  }

  return (
    <ItemRow
      icon={
        <IconBox>
          <Wifi className="size-[18px]" aria-hidden="true" />
        </IconBox>
      }
      title={t("title")}
      line={line}
      controls={
        <>
          <Slot>
            <ExpandButton
              open={open}
              onOpenChange={setOpen}
              label={t("details")}
            />
          </Slot>
          {served ? (
            <Pill>{t("viaThis")}</Pill>
          ) : (
            <Switch
              checked={running}
              disabled={direct.busy || status === undefined}
              onCheckedChange={onToggle}
              aria-label={t("switchLabel")}
            />
          )}
        </>
      }
      detail={detail}
      onToggle={() => setOpen((was) => !was)}
    />
  )
}
