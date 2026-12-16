"use client"

/**
 * "Connect a device": how a phone or another computer gets in, by either
 * method. Opened from the status bar and from Settings → Remote access.
 *
 * - Any network (relay): arms a pairing secret on every online relay while
 *   the dialog is open and shows its link as a QR code. The secret is good
 *   for one device and five minutes; the backend arms a fresh one after a
 *   scan or on expiry (and announces it), which replaces the code here. If
 *   none comes, the expired code offers to make a new one. Closing the
 *   dialog withdraws the secret, unless another window has armed its own
 *   since (there is one armed secret for the whole computer); a dialog whose
 *   secret was withdrawn elsewhere arms a new one.
 * - Direct access: the address as a QR code, and the access token every
 *   direct-access browser shares.
 *
 * A tab whose method is off says why, with a way to turn it on.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  Check,
  Copy,
  Info,
  RadioTower,
  RefreshCw,
  Settings2,
  TriangleAlert,
  Wifi,
} from "lucide-react"
import { QRCodeSVG } from "qrcode.react"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { useCopiedFlag } from "@/hooks/use-copied-flag"
import { getWebServerStatus, type WebServerInfo } from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import {
  cancelRelayPairing,
  getRelayStatus,
  setRelayEnabled,
  startRelayPairing,
} from "@/lib/remote-access/api"
import type { RelayPairing, RelayStatus } from "@/lib/remote-access/types"
import {
  toLocalDeadline,
  useRelayStatus,
} from "@/lib/remote-access/use-remote-access"
import { isDesktop } from "@/lib/transport"
import { copyTextToClipboard, cn } from "@/lib/utils"
import { useLocalWebServerStatus } from "@/lib/web-service/use-local-web-server-status"

import {
  formatCountdown,
  openRemoteAccessSettings,
  useSecondsLeft,
} from "./helpers"
import { isLoopbackAddress } from "./summary"

export type ConnectDeviceTab = "relay" | "direct"

const QR_SIZE = 184

/** A relay that can open a pairing link: online and serving the Shell. */
export function canPairThroughRelay(
  status: RelayStatus | null | undefined
): boolean {
  if (!status?.enabled) return false
  return status.links.some((l) => l.enabled && l.state === "online" && l.shell)
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const t = useTranslations("RemoteAccess.connect")
  const [copied, markCopied] = useCopiedFlag()
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      onClick={async () => {
        if (await copyTextToClipboard(text)) markCopied()
      }}
    >
      {copied ? <Check className="text-green-500" /> : <Copy />}
      {copied ? t("copied") : label}
    </Button>
  )
}

function QrCode({ value, children }: { value: string; children?: ReactNode }) {
  return (
    <div className="relative shrink-0 self-center rounded-lg bg-white p-3">
      <QRCodeSVG value={value} size={QR_SIZE} marginSize={0} />
      {children}
    </div>
  )
}

/** Picks one of a few short options (relays, addresses) with small chips. */
function ChoiceChips({
  label,
  options,
  value,
  onChange,
}: {
  label: string
  options: { value: string; label: string }[]
  value: string
  onChange: (value: string) => void
}) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <span className="text-xs text-muted-foreground">{label}</span>
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={option.value === value}
          onClick={() => onChange(option.value)}
          className={cn(
            "max-w-full truncate rounded-full border px-2 py-0.5 text-xs transition-colors",
            option.value === value
              ? "border-foreground/40 bg-muted text-foreground"
              : "border-border text-muted-foreground hover:text-foreground"
          )}
        >
          {option.label}
        </button>
      ))}
    </div>
  )
}

function Steps({ steps }: { steps: ReactNode[] }) {
  return (
    <ol className="grid list-decimal gap-1 ps-4 text-sm marker:text-muted-foreground">
      {steps.map((step, i) => (
        <li key={i}>{step}</li>
      ))}
    </ol>
  )
}

function Unavailable({
  message,
  detail,
  children,
}: {
  message: string
  detail?: string | null
  children?: ReactNode
}) {
  return (
    <div className="grid gap-3 rounded-xl border bg-muted/30 p-4">
      <div className="flex items-start gap-2 text-sm">
        <Info className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        <div className="grid gap-1">
          <p>{message}</p>
          {detail && <p className="text-xs text-muted-foreground">{detail}</p>}
        </div>
      </div>
      {children && <div className="flex flex-wrap gap-2">{children}</div>}
    </div>
  )
}

function SettingsButton() {
  const t = useTranslations("RemoteAccess.connect")
  return (
    <Button
      type="button"
      size="sm"
      variant="outline"
      onClick={openRemoteAccessSettings}
    >
      <Settings2 />
      {t("openSettings")}
    </Button>
  )
}

const codeChunk = (chunks: ReactNode) => (
  <code className="text-xs break-all">{chunks}</code>
)

/** The host part of a link, for naming the relay it opens through. */
function linkHost(link: string): string {
  try {
    return new URL(link).host
  } catch {
    return link
  }
}

interface Armed {
  pairing: RelayPairing
  /** `pairing.expiresAt` on this window's clock. */
  deadline: number
  /** The backend's status has been seen holding `pairing`. */
  confirmed: boolean
}

function samePairing(a: RelayPairing, b: RelayPairing): boolean {
  return a.link === b.link && a.expiresAt === b.expiresAt
}

/**
 * `armed` as the backend's live pairing has it now. A newer secret (armed
 * after a scan, on expiry, or by another window) takes over, its deadline
 * moved onto this clock by the offset learned from ours. Once the status
 * has shown ours, its disappearance (or an older one in its place) means it
 * was withdrawn: `null`. Before that, the status has just not caught up.
 */
function followLive(armed: Armed, live: RelayPairing | null): Armed | null {
  if (live && samePairing(live, armed.pairing)) {
    return armed.confirmed ? armed : { ...armed, confirmed: true }
  }
  if (live && live.expiresAt > armed.pairing.expiresAt) {
    return {
      pairing: live,
      deadline: live.expiresAt + (armed.deadline - armed.pairing.expiresAt),
      confirmed: true,
    }
  }
  return armed.confirmed ? null : armed
}

/**
 * Withdraws the armed pairing if it is still `mine` — another window may
 * have armed its own since, which stays. With none showing, the backend may
 * still hold ours waiting for a relay; that goes too. Nothing goes once
 * `superseded` says this dialog has started arming again (its new secret
 * replaces the old one anyway).
 */
async function withdrawIfMine(
  mine: RelayPairing | null,
  superseded: () => boolean
): Promise<void> {
  // Nothing shown yet: an arming still in flight withdraws itself when its
  // answer lands (see `arm`).
  if (!mine) return
  try {
    const current = (await getRelayStatus()).pairing
    if (current && !samePairing(current, mine)) return
    if (superseded()) return
    await cancelRelayPairing()
  } catch {
    // Left armed; it expires on its own.
  }
}

function RelayTab({
  status,
  onEnable,
}: {
  status: RelayStatus | null | undefined
  onEnable: () => void
}) {
  const t = useTranslations("RemoteAccess.connect")
  const canPair = canPairThroughRelay(status)
  const [armed, setArmed] = useState<Armed | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [via, setVia] = useState("")
  /** Bumped each time the backend withdraws the pairing shown here. */
  const [withdrawals, setWithdrawals] = useState(0)
  /** The arming session of the current open stretch; dropped answers from
   *  an earlier one land nowhere. */
  const sessionRef = useRef({ alive: false })
  /** The pairing shown, for withdrawing it on close. */
  const shownRef = useRef<RelayPairing | null>(null)

  // Answers land in `.then` callbacks, never synchronously: the effect below
  // arms on open.
  const arm = useCallback(
    (session: { alive: boolean }): Promise<void> =>
      startRelayPairing().then(
        (pairing) => {
          if (!session.alive) {
            // Armed after the dialog closed: withdraw it, unless another
            // window has armed its own since.
            void withdrawIfMine(pairing, () => sessionRef.current !== session)
            return
          }
          const deadline = toLocalDeadline(pairing.expiresAt, Date.now())
          setArmed({ pairing, deadline, confirmed: false })
          setError(null)
        },
        (e: unknown) => {
          if (!session.alive) return
          // The backend says why it could not arm; say it in this page's
          // words.
          const detail = extractAppCommandError(e)?.detail?.trim()
          setError(
            detail === "relay_off"
              ? t("relayOff")
              : detail === "no_online_relay"
                ? t("relayNoneOnline")
                : toErrorMessage(e)
          )
        }
      ),
    [t]
  )

  useEffect(() => {
    if (!canPair) return
    const session = { alive: true }
    sessionRef.current = session
    void arm(session)
    return () => {
      session.alive = false
      void withdrawIfMine(
        shownRef.current,
        () => sessionRef.current !== session
      )
    }
  }, [canPair, arm])

  // Follow the backend's live pairing (see `followLive`).
  const live = status?.pairing ?? null
  const followed = armed ? followLive(armed, live) : null
  if (followed !== armed) {
    setArmed(followed)
    if (followed === null) {
      setVia("")
      setWithdrawals((n) => n + 1)
    }
  }

  const armRef = useRef(arm)
  useEffect(() => {
    shownRef.current = followed?.pairing ?? null
    armRef.current = arm
  })

  // Withdrawn elsewhere (another window's dialog closed): arm a new one.
  useEffect(() => {
    const session = sessionRef.current
    if (withdrawals === 0 || !session.alive) return
    void armRef.current(session)
  }, [withdrawals])

  const pairing = followed?.pairing ?? null
  const secondsLeft = useSecondsLeft(followed?.deadline ?? null)
  const expired = pairing !== null && secondsLeft === 0

  const regenerate = async () => {
    setBusy(true)
    setError(null)
    setVia("")
    await arm(sessionRef.current)
    setBusy(false)
  }

  if (status === undefined) {
    return <p className="text-sm text-muted-foreground">{t("loading")}</p>
  }
  if (!canPair) {
    const on = status?.enabled === true
    let detail: string | null = null
    if (status === null) detail = t("relayUnavailable")
    else if (on) detail = t("relayNoneOnline")
    return (
      <Unavailable message={t("relayOff")} detail={detail}>
        {status && !on && (
          <Button type="button" size="sm" onClick={onEnable}>
            <RadioTower />
            {t("enableRelay")}
          </Button>
        )}
        <SettingsButton />
      </Unavailable>
    )
  }

  if (!pairing) {
    return error ? (
      <Unavailable message={t("pairingFailed", { message: error })}>
        <Button
          type="button"
          size="sm"
          disabled={busy}
          onClick={() => void regenerate()}
        >
          <RefreshCw />
          {t("retry")}
        </Button>
      </Unavailable>
    ) : (
      <p className="text-sm text-muted-foreground">{t("generating")}</p>
    )
  }

  const alternatives = pairing.alternatives
  const chosen = alternatives.find((a) => a.relayId === via)
  const link = chosen?.url ?? pairing.link

  return (
    <div className="flex flex-col gap-4 sm:flex-row">
      <QrCode value={link}>
        {expired && (
          <div className="absolute inset-0 grid place-items-center rounded-lg bg-background/90 p-2 text-center">
            <div className="grid justify-items-center gap-2 text-sm">
              <span>{t("expired")}</span>
              <Button
                type="button"
                size="xs"
                variant="outline"
                disabled={busy}
                onClick={() => void regenerate()}
              >
                <RefreshCw />
                {t("regenerate")}
              </Button>
            </div>
          </div>
        )}
      </QrCode>
      <div className="grid min-w-0 flex-1 content-start gap-3">
        <Steps
          steps={[
            t("relaySteps.scan"),
            t("relaySteps.approve"),
            t("relaySteps.done"),
          ]}
        />
        <p className="text-xs text-muted-foreground" aria-live="polite">
          {expired
            ? t("expired")
            : t("expiresIn", { time: formatCountdown(secondsLeft) })}
        </p>
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {t("pairingFailed", { message: error })}
          </p>
        )}
        <div className="flex flex-wrap gap-2">
          <CopyButton text={link} label={t("copyLink")} />
        </div>
        {alternatives.length > 0 && (
          <ChoiceChips
            label={t("openVia")}
            value={chosen ? chosen.relayId : ""}
            onChange={setVia}
            options={[
              { value: "", label: linkHost(pairing.link) },
              ...alternatives.map((a) => ({
                value: a.relayId,
                label: a.relayName,
              })),
            ]}
          />
        )}
      </div>
    </div>
  )
}

/** `undefined` until known, `null` while direct access is off. */
type MaybeInfo = WebServerInfo | null | undefined

/** Direct access's addresses and token, as this window can know them. */
function useDirectInfo(server: boolean): MaybeInfo {
  // The desktop follows its own web service live.
  const { status } = useLocalWebServerStatus()
  // A browser on codeg-server: the server is what it is talking to.
  const [serverInfo, setServerInfo] = useState<MaybeInfo>(undefined)
  useEffect(() => {
    if (!server) return
    let alive = true
    getWebServerStatus()
      .then((info) => {
        if (alive) setServerInfo(info)
      })
      .catch(() => {
        if (alive) setServerInfo(null)
      })
    return () => {
      alive = false
    }
  }, [server])
  return server ? serverInfo : status
}

function DirectTab({ server }: { server: boolean }) {
  const t = useTranslations("RemoteAccess.connect")
  const info = useDirectInfo(server)
  const [picked, setPicked] = useState("")

  if (!server && info === undefined) {
    return <p className="text-sm text-muted-foreground">{t("loading")}</p>
  }
  if (!server && !info) {
    return (
      <Unavailable message={t("directOff")}>
        <SettingsButton />
      </Unavailable>
    )
  }

  // On codeg-server, the address this browser opened comes first: the
  // server's own view of its interfaces may be a container's.
  const addresses: string[] = []
  if (server && typeof window !== "undefined") {
    addresses.push(window.location.origin)
  }
  for (const address of info?.addresses ?? []) {
    if (!addresses.includes(address)) addresses.push(address)
  }
  const reachable = addresses.filter((a) => !isLoopbackAddress(a))
  const choices = reachable.length > 0 ? reachable : addresses
  const address = choices.includes(picked) ? picked : (choices[0] ?? "")
  const loopbackOnly = !server && reachable.length === 0
  const token = info?.token ?? ""

  return (
    <div className="flex flex-col gap-4 sm:flex-row">
      {address && <QrCode value={address} />}
      <div className="grid min-w-0 flex-1 content-start gap-3">
        {loopbackOnly && (
          <div className="flex items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2 text-xs">
            <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-amber-500" />
            <span>{t("directLoopback", { address })}</span>
          </div>
        )}
        <Steps
          steps={[
            server ? t("directSteps.networkServer") : t("directSteps.network"),
            t.rich("directSteps.open", { address, code: codeChunk }),
            t("directSteps.token"),
          ]}
        />
        {choices.length > 1 && (
          <ChoiceChips
            label={t("address")}
            value={address}
            onChange={setPicked}
            options={choices.map((a) => ({ value: a, label: linkHost(a) }))}
          />
        )}
        <div className="flex flex-wrap gap-2">
          {address && <CopyButton text={address} label={t("copyAddress")} />}
          {token && <CopyButton text={token} label={t("copyToken")} />}
        </div>
        <p className="text-xs text-muted-foreground">{t("directShared")}</p>
      </div>
    </div>
  )
}

function ConnectDeviceBody({ defaultTab }: { defaultTab?: ConnectDeviceTab }) {
  const t = useTranslations("RemoteAccess.connect")
  const [server] = useState(() => !isDesktop())
  const { status, refresh } = useRelayStatus()
  const { status: webStatus } = useLocalWebServerStatus()
  const [chosen, setChosen] = useState<ConnectDeviceTab | null>(
    defaultTab ?? null
  )
  const [enableError, setEnableError] = useState<string | null>(null)

  const relayReady = canPairThroughRelay(status)
  const directReady = server || Boolean(webStatus)
  // Until a tab is picked, open the one that works (relay first).
  const tab: ConnectDeviceTab =
    chosen ?? (!relayReady && directReady ? "direct" : "relay")

  const enableRelay = async () => {
    setEnableError(null)
    try {
      await setRelayEnabled(true)
    } catch (e) {
      setEnableError(toErrorMessage(e))
    }
    await refresh()
  }

  const label = (text: string, ready: boolean) =>
    ready ? text : `${text} · ${t("tabOff")}`

  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("title")}</DialogTitle>
        <DialogDescription>{t("description")}</DialogDescription>
      </DialogHeader>
      <Tabs
        value={tab}
        onValueChange={(value) => setChosen(value as ConnectDeviceTab)}
        className="gap-4"
      >
        <TabsList className="w-full">
          <TabsTrigger value="relay">
            <RadioTower />
            {label(t("tabRelay"), relayReady)}
          </TabsTrigger>
          <TabsTrigger value="direct">
            <Wifi />
            {label(t("tabDirect"), directReady)}
          </TabsTrigger>
        </TabsList>
        <TabsContent value="relay">
          <RelayTab status={status} onEnable={() => void enableRelay()} />
          {enableError && (
            <p role="alert" className="mt-2 text-xs text-destructive">
              {enableError}
            </p>
          )}
        </TabsContent>
        <TabsContent value="direct">
          <DirectTab server={server} />
        </TabsContent>
      </Tabs>
    </>
  )
}

export function ConnectDeviceDialog(props: {
  open: boolean
  onOpenChange: (open: boolean) => void
  defaultTab?: ConnectDeviceTab
}) {
  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent className="sm:max-w-xl">
        {/* Mounted only while open: opening arms a pairing secret, closing
            withdraws it. */}
        {props.open && <ConnectDeviceBody defaultTab={props.defaultTab} />}
      </DialogContent>
    </Dialog>
  )
}
