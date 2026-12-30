"use client"

/**
 * "Add device": how a phone or another computer gets in, by either method.
 * Opened from the status bar and from Settings → Remote access.
 *
 * - Any network (relay): keeps pairing open while the dialog is open and
 *   shows the armed secret's link as a QR code. Each dialog holds pairing
 *   open under its own id, renewing that lease while open; every open
 *   dialog (in any window) shows the same secret, and pairing closes once
 *   the last one closes. The secret is good for one device and five
 *   minutes; the backend arms a fresh one after a scan or on expiry (and
 *   announces it), which replaces the code here. If none comes, the expired
 *   code offers to make a new one.
 *
 *   The scanned device's approval is answered right here: while this tab is
 *   open, a request turns the dialog into the verification step (and the
 *   global approval dialog of this window stays away), then into "added".
 * - Direct access: a QR code for the Codeg app on a phone, naming this
 *   computer's direct-access addresses and a one-time pairing code (never
 *   the access token). It follows the relay's lease design: each dialog
 *   holds pairing open under its own id, every open dialog shows the same
 *   code, which is good for one device and five minutes; the backend arms
 *   and announces a fresh one after a scan or on expiry. The device that
 *   scanned it asks to be added, answered in this dialog whichever tab it
 *   shows. The address as a QR code and the access token every
 *   direct-access browser shares stay available under "Add manually".
 *
 * A tab whose method is off says why, with a way to turn it on.
 *
 * Under the code, where to get the Codeg app for a phone: either code is best
 * scanned with it (a relay's also opens in the browser from the camera).
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  Check,
  Copy,
  Info,
  KeyRound,
  RefreshCw,
  Smartphone,
  TriangleAlert,
  Wifi,
} from "lucide-react"
import { QRCodeSVG } from "qrcode.react"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
  type SharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { SrnRingIcon } from "@/components/srn-ring-icon"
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
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { useCopiedFlag } from "@/hooks/use-copied-flag"
import {
  getWebServerStatus,
  getWebServiceConfig,
  startWebServer,
  type WebServerInfo,
} from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import {
  cancelDirectPairing,
  cancelRelayPairing,
  startDirectPairing,
  startRelayPairing,
} from "@/lib/remote-access/api"
import { sharedTokenOf } from "@/lib/remote-access/direct-token"
import { openUrl, subscribe } from "@/lib/platform"
import { ensureDeviceToken } from "@/lib/transport/web-auth"
import {
  DIRECT_APPROVAL_REQUESTED_EVENT,
  DIRECT_PAIRING_CODE_EVENT,
  type DirectPairingCode,
  type RelayPairing,
  type RelayStatus,
} from "@/lib/remote-access/types"
import {
  toLocalDeadline,
  useRelayStatus,
} from "@/lib/remote-access/use-remote-access"
import { isDesktop } from "@/lib/transport"
import { copyTextToClipboard, cn } from "@/lib/utils"
import { asWebServiceHost, isLoopbackHost } from "@/lib/web-service/hosts"
import { useWebServerStartErrorMessage } from "@/lib/web-service/start-error"
import { useLocalWebServerStatus } from "@/lib/web-service/use-local-web-server-status"

import {
  ApprovalFooter,
  ApprovalHeader,
  ApprovalNotices,
  ApprovalPane,
  DEVICE_DIALOG_CLASS,
  DevicePane,
  DialogFooterBar,
  useApprovalDecision,
} from "./approval-dialog"
import {
  useApprovalQueue,
  useInlineApprovalSurface,
  type PendingApproval,
} from "./approval-queue"
import { AndroidMark, AppleMark } from "./device-kind-icon"
import {
  formatCountdown,
  openRemoteAccessSettings,
  useSecondsLeft,
} from "./helpers"
import { isLoopbackAddress } from "./summary"

export type ConnectDeviceTab = "relay" | "direct"

/** The QR code inside its 196px frame (10px padding). */
const QR_SIZE = 176

/** The port direct access starts on when none was saved. */
const DEFAULT_DIRECT_PORT = 3080

/**
 * A pairing link naming the language Codeg is shown in (`?hl=`), so the
 * relay's page opens in it rather than in the phone's language.
 */
export function withShellLanguage(link: string, locale: string): string {
  const hash = link.indexOf("#")
  if (hash < 0) return link
  const head = link.slice(0, hash)
  if (head.includes("?")) return link
  return `${head}?hl=${encodeURIComponent(locale)}${link.slice(hash)}`
}

/** A relay that can open a pairing link: online and serving the Shell. */
export function canPairThroughRelay(
  status: RelayStatus | null | undefined
): boolean {
  if (!status?.enabled) return false
  return status.links.some((l) => l.enabled && l.state === "online" && l.shell)
}

function CopyButton({
  text,
  label,
  icon,
}: {
  text: string
  label: string
  icon?: ReactNode
}) {
  const t = useTranslations("RemoteAccess.connect")
  const [copied, markCopied] = useCopiedFlag()
  return (
    <Button
      type="button"
      size="sm"
      variant="outline"
      onClick={async () => {
        if (await copyTextToClipboard(text)) markCopied()
      }}
    >
      {copied ? (
        <Check className="text-emerald-600 dark:text-emerald-400" />
      ) : (
        (icon ?? <Copy />)
      )}
      {copied ? t("copied") : label}
    </Button>
  )
}

/** The 196px white frame the QR code sits in. */
function QrFrame({ children }: { children?: ReactNode }) {
  return (
    <div className="relative size-[196px] rounded-xl bg-white p-2.5 ring-1 ring-border">
      {children}
    </div>
  )
}

/** `label` names the code for a screen reader (the drawing says nothing). */
function QrCode({
  value,
  label,
  children,
}: {
  value: string
  label: string
  children?: ReactNode
}) {
  return (
    <QrFrame>
      <QRCodeSVG
        value={value}
        size={QR_SIZE}
        marginSize={0}
        role="img"
        aria-label={label}
        className="block size-full"
      />
      {children}
    </QrFrame>
  )
}

/** Stands where the QR code will be, while it is being made. */
function QrPlaceholder() {
  return <div className="size-[196px] animate-pulse rounded-xl bg-muted" />
}

interface Step {
  title: ReactNode
  detail: ReactNode
}

/**
 * Three numbered steps beside the QR code, the first at its top edge and the
 * last at its bottom edge, joined by a line. `current` is the step under
 * way (-1 for none): the ones before it show as done.
 */
function Stepper({ steps, current }: { steps: Step[]; current: number }) {
  return (
    <ol className="flex flex-col sm:h-[196px]">
      {steps.map((step, i) => {
        const done = i < current
        const now = i === current
        const last = i === steps.length - 1
        return (
          <li
            key={i}
            aria-current={now ? "step" : undefined}
            className={cn(
              "relative flex items-start gap-3",
              // Every step but the last stretches down to the next one and
              // carries the line to it, so the last sits on the bottom edge.
              !last &&
                "pb-3 before:absolute before:top-[23px] before:bottom-0 before:left-[11px] before:w-px before:bg-border sm:flex-1"
            )}
          >
            <span
              className={cn(
                "grid size-[23px] shrink-0 place-items-center rounded-4xl border bg-background text-[11px] font-semibold text-muted-foreground",
                now && "border-primary bg-primary text-primary-foreground",
                done && "border-emerald-500 bg-emerald-500 text-white"
              )}
            >
              {done ? <Check className="size-3" /> : i + 1}
            </span>
            <div className="min-w-0">
              <div className="text-[13px] leading-[23px] font-medium">
                {step.title}
              </div>
              <div className="text-xs leading-normal text-muted-foreground">
                {step.detail}
              </div>
            </div>
          </li>
        )
      })}
    </ol>
  )
}

/** Where the Codeg app is downloaded, as `sites/codeg-app`'s add page links
 *  it. Android's APKs are on the repository's releases, among the desktop's:
 *  the search lists the app's own, newest first. It matches whole words of
 *  the tag (`mobile-v` finds nothing), so 3.0 needs `mobile-v3` here. */
const APP_DOWNLOADS = [
  {
    platform: "iPhone / iPad",
    url: "https://apps.apple.com/app/codeg-client/id6785199071",
    Icon: AppleMark,
  },
  {
    platform: "Android",
    url: "https://github.com/spacering-net/codeg/releases?q=mobile-v2&expanded=true",
    Icon: AndroidMark,
  },
]

/** The Codeg app for phones, with a download button for each system: under
 *  the code (or what stands in for it) on either tab. */
function AppDownloads() {
  const t = useTranslations("RemoteAccess.connect")
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2.5 rounded-lg bg-muted px-3.5 py-2.5">
      <Smartphone
        className="size-[18px] shrink-0 text-muted-foreground"
        aria-hidden="true"
      />
      <p className="min-w-[140px] flex-1 text-[13px] font-semibold">
        {t("appTitle")}
      </p>
      <div className="flex flex-wrap gap-2">
        {APP_DOWNLOADS.map(({ platform, url, Icon }) => (
          <Button
            key={platform}
            type="button"
            size="sm"
            variant="outline"
            aria-label={t("appDownload", { platform })}
            onClick={() => void openUrl(url)}
          >
            <Icon />
            {platform}
          </Button>
        ))}
      </div>
    </div>
  )
}

/** A method that is off (or cannot be used right now): why, and the way on. */
function Unavailable({
  icon,
  title,
  detail,
  children,
}: {
  icon?: ReactNode
  title: string
  detail?: string | null
  children?: ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-3 rounded-lg bg-muted p-3.5 text-xs text-muted-foreground">
      <span className="shrink-0 [&_svg]:size-[18px]">{icon ?? <Info />}</span>
      <div className="grid min-w-0 flex-1 gap-0.5">
        <p className="text-[13px] font-semibold text-foreground">{title}</p>
        {detail && <p>{detail}</p>}
      </div>
      {children && <div className="flex shrink-0 gap-2">{children}</div>}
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
      onClick={() => openRemoteAccessSettings()}
    >
      {t("openSettings")}
    </Button>
  )
}

const codeChunk = (chunks: ReactNode) => (
  <code className="font-mono text-[11.5px] break-all text-foreground">
    {chunks}
  </code>
)

/** The host part of a link, for naming the relay it opens through. */
function linkHost(link: string): string {
  try {
    return new URL(link).host
  } catch {
    return link
  }
}

function originOf(link: string): string {
  try {
    return new URL(link).origin
  } catch {
    return link
  }
}

/**
 * What to call the relay a link opens through: "SpaceRing · <region>" for
 * the hosted relay, a self-hosted relay's own name, else `fallback`.
 */
function useRelayLabel(status: RelayStatus | null | undefined) {
  const tr = useTranslations("RemoteAccess")
  const locale = useLocale()
  return (relayId: string | null, link: string, fallback: string): string => {
    const links = status?.links ?? []
    const origin = originOf(link)
    const found = relayId
      ? links.find((l) => l.id === relayId)
      : links.find((l) => l.url !== null && originOf(l.url) === origin)
    if (found?.kind === "srn") {
      const regions = status?.srnRegion
      const region = regions?.regions.find((r) => r.id === regions.selected)
      const regionName = region
        ? region.names[locale]?.trim() || region.name
        : null
      return regionName ? `${tr("spaceRing")} · ${regionName}` : tr("spaceRing")
    }
    return found?.name || fallback
  }
}

/** How often an open dialog renews its hold on pairing; well inside the
 *  backend's five-minute lease. */
const PAIRING_RENEW_MS = 120_000

/** A random id for one dialog's hold on pairing (URL-safe). */
function newPairingHolder(): string {
  const bytes = new Uint8Array(16)
  crypto.getRandomValues(bytes)
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")
}

interface Shown {
  pairing: RelayPairing
  /** `pairing.expiresAt` on this window's clock. */
  deadline: number
}

function samePairing(a: RelayPairing, b: RelayPairing): boolean {
  return a.link === b.link && a.expiresAt === b.expiresAt
}

/** `next` replaces `shown` unless it is the same pairing or an older one. */
function replaces(next: RelayPairing, shown: Shown | null): boolean {
  if (!shown) return true
  return (
    !samePairing(next, shown.pairing) &&
    next.expiresAt >= shown.pairing.expiresAt
  )
}

/** The Select value standing for the QR code's own link. */
const PRIMARY_LINK = "primary"

function RelayTab({ status }: { status: RelayStatus | null | undefined }) {
  // The token confirmed once is used again for the renewals while the
  // dialog stays open (in memory only).
  const tokenConfirm = useSharedTokenConfirm({ remember: true })
  return (
    <>
      <RelayTabBody status={status} confirm={tokenConfirm.run} />
      {tokenConfirm.dialog}
    </>
  )
}

function RelayTabBody({
  status,
  confirm,
}: {
  status: RelayStatus | null | undefined
  confirm: SharedTokenConfirm["run"]
}) {
  const t = useTranslations("RemoteAccess.connect")
  const locale = useLocale()
  const relayLabel = useRelayLabel(status)
  const canPair = canPairThroughRelay(status)
  const [holder] = useState(newPairingHolder)
  const [shown, setShown] = useState<Shown | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [via, setVia] = useState("")
  /** The holding session of the current open stretch; answers from an
   *  earlier one land nowhere. */
  const sessionRef = useRef({ alive: false })
  /** Starts still waiting for an answer. */
  const startingRef = useRef(0)
  const shownRef = useRef<Shown | null>(null)

  // Answers land in `.then` callbacks, never synchronously: the effect below
  // starts on open.
  const arm = useCallback(
    (session: { alive: boolean }): Promise<void> => {
      startingRef.current += 1
      return confirm((...o) => startRelayPairing(holder, ...o))
        .then(
          (pairing) => {
            if (!session.alive) {
              // Answered after the dialog closed: let go again, unless this
              // dialog holds pairing anew since.
              if (!sessionRef.current.alive) {
                void cancelRelayPairing(holder).catch(() => {})
              }
              return
            }
            const deadline = toLocalDeadline(pairing.expiresAt, Date.now())
            setShown((prev) =>
              replaces(pairing, prev) ? { pairing, deadline } : prev
            )
            setError(null)
          },
          (e: unknown) => {
            if (!session.alive) return
            // The backend says why it could not arm; say it in this page's
            // words.
            const detail = extractAppCommandError(e)?.detail?.trim()
            setError(
              isSharedTokenCancel(e)
                ? t("needsAccessToken")
                : detail === "relay_off"
                  ? t("relayOffTitle")
                  : detail === "no_online_relay"
                    ? t("relayNoneOnlineTitle")
                    : toErrorMessage(e)
            )
          }
        )
        .finally(() => {
          startingRef.current -= 1
        })
    },
    [t, holder, confirm]
  )

  // Hold pairing open while the dialog is, renewing the lease; let go on
  // close.
  useEffect(() => {
    if (!canPair) return
    const session = { alive: true }
    sessionRef.current = session
    void arm(session)
    const renew = setInterval(() => {
      // Not over a start still waiting (on the access token, say).
      if (startingRef.current === 0) void arm(session)
    }, PAIRING_RENEW_MS)
    return () => {
      session.alive = false
      clearInterval(renew)
      void cancelRelayPairing(holder).catch(() => {})
    }
  }, [canPair, arm, holder])

  // A newer pairing in the backend's live status (armed after a scan or on
  // expiry) replaces the one shown, its deadline moved onto this clock by
  // the offset learned from ours.
  const live = status?.pairing ?? null
  if (shown && live && replaces(live, shown)) {
    setShown({
      pairing: live,
      deadline: live.expiresAt + (shown.deadline - shown.pairing.expiresAt),
    })
  }

  useEffect(() => {
    shownRef.current = shown
  })

  // The status says pairing is closed while this dialog shows a code (its
  // lease lapsed): open it again.
  useEffect(() => {
    const session = sessionRef.current
    if (!session.alive || status?.pairing || !shownRef.current) return
    if (startingRef.current > 0) return
    void arm(session)
  }, [status, arm])

  const pairing = shown?.pairing ?? null
  const secondsLeft = useSecondsLeft(shown?.deadline ?? null)
  // Relays are on, but the one the code opens through dropped: the code is
  // dead until one is back (which arms a new one).
  const disconnected = !canPair && pairing !== null && status?.enabled === true
  const expired = pairing !== null && (secondsLeft === 0 || disconnected)

  const regenerate = async () => {
    setBusy(true)
    setError(null)
    setVia("")
    await arm(sessionRef.current)
    setBusy(false)
  }

  const steps: Step[] = [
    { title: t("relaySteps.scan.title"), detail: t("relaySteps.scan.detail") },
    {
      title: t("relaySteps.verify.title"),
      detail: t("relaySteps.verify.detail"),
    },
    { title: t("relaySteps.done.title"), detail: t("relaySteps.done.detail") },
  ]

  if (status === undefined) {
    return (
      <>
        <DevicePane left={<QrPlaceholder />}>
          <Stepper steps={steps} current={0} />
        </DevicePane>
        <AppDownloads />
        <DialogFooterBar>
          <span className="text-xs text-muted-foreground">{t("loading")}</span>
        </DialogFooterBar>
      </>
    )
  }
  if (!canPair && !disconnected) {
    let title = t("relayOffTitle")
    let detail: string | null = t("relayOffDetail")
    if (status === null) {
      title = t("relayUnavailable")
      detail = null
    } else if (status.enabled) {
      title = t("relayNoneOnlineTitle")
      detail = t("relayNoneOnlineDetail")
    }
    return (
      <>
        <Unavailable icon={<SrnRingIcon />} title={title} detail={detail}>
          <SettingsButton />
        </Unavailable>
        <AppDownloads />
      </>
    )
  }

  if (!pairing) {
    return error ? (
      <>
        <Unavailable title={t("pairingFailed", { message: error })}>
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
        <AppDownloads />
      </>
    ) : (
      <>
        <DevicePane left={<QrPlaceholder />}>
          <Stepper steps={steps} current={0} />
        </DevicePane>
        <AppDownloads />
        <DialogFooterBar>
          <span className="text-xs text-muted-foreground">
            {t("generating")}
          </span>
        </DialogFooterBar>
      </>
    )
  }

  const alternatives = pairing.alternatives
  const chosen = alternatives.find((a) => a.relayId === via)
  const link = withShellLanguage(chosen?.url ?? pairing.link, locale)
  const primaryLabel = relayLabel(null, pairing.link, linkHost(pairing.link))
  const chosenLabel = chosen
    ? relayLabel(chosen.relayId, chosen.url, chosen.relayName)
    : primaryLabel

  let footStatus: ReactNode
  if (error) {
    footStatus = (
      <span role="alert" className="min-w-0 text-xs text-destructive">
        {t("pairingFailed", { message: error })}
      </span>
    )
  } else if (disconnected) {
    footStatus = (
      <span className="text-xs text-amber-700 dark:text-amber-400">
        {t("disconnected")}
      </span>
    )
  } else if (expired) {
    footStatus = (
      <span className="text-xs text-amber-700 dark:text-amber-400">
        {t("expired")}
      </span>
    )
  } else {
    footStatus = (
      <>
        <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
          <span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
          {t("waiting")}
        </span>
        <span className="text-xs text-muted-foreground tabular-nums">
          {t("renewsIn", { time: formatCountdown(secondsLeft) })}
        </span>
      </>
    )
  }

  return (
    <>
      <DevicePane
        left={
          <QrCode value={link} label={t("qrPairingLabel")}>
            {expired && (
              <div className="absolute inset-0 grid content-center justify-items-center gap-2 rounded-xl bg-white/95 p-3 text-center text-xs text-neutral-900">
                <span>{t("expired")}</span>
                <Button
                  type="button"
                  size="xs"
                  variant="outline"
                  className="border-neutral-200 bg-white text-neutral-900 hover:bg-neutral-100 hover:text-neutral-900 dark:border-neutral-200 dark:bg-white dark:hover:bg-neutral-100"
                  disabled={busy || disconnected}
                  onClick={() => void regenerate()}
                >
                  <RefreshCw />
                  {t("regenerate")}
                </Button>
              </div>
            )}
          </QrCode>
        }
      >
        <Stepper steps={steps} current={0} />
      </DevicePane>
      <AppDownloads />
      <DialogFooterBar>
        {footStatus}
        <span className="grow" />
        {!disconnected && (
          <>
            {alternatives.length > 0 && (
              <Select
                value={chosen ? chosen.relayId : PRIMARY_LINK}
                onValueChange={(value) =>
                  setVia(value === PRIMARY_LINK ? "" : value)
                }
              >
                <SelectTrigger
                  size="sm"
                  aria-label={t("relayChooser")}
                  className="max-w-[220px] text-xs"
                >
                  <SelectValue>{t("via", { relay: chosenLabel })}</SelectValue>
                </SelectTrigger>
                <SelectContent position="popper" align="end">
                  <SelectItem value={PRIMARY_LINK}>{primaryLabel}</SelectItem>
                  {alternatives.map((a) => (
                    <SelectItem key={a.relayId} value={a.relayId}>
                      {relayLabel(a.relayId, a.url, a.relayName)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            )}
            <CopyButton text={link} label={t("copyLink")} />
          </>
        )}
      </DialogFooterBar>
    </>
  )
}

/** `undefined` until known, `null` while direct access is off. */
type MaybeInfo = WebServerInfo | null | undefined

/** Direct access's addresses and token, as this window can know them. */
function useDirectInfo(server: boolean, desktopStatus: MaybeInfo): MaybeInfo {
  // A browser on codeg-server: the server is what it is talking to.
  const [serverInfo, setServerInfo] = useState<MaybeInfo>(undefined)
  useEffect(() => {
    if (!server) return
    let alive = true
    // Asked with the shared token while it is being exchanged, the answer
    // would carry it, and it would stay on screen after the exchange.
    ensureDeviceToken()
      .then(() => getWebServerStatus())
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
  // The desktop follows its own web service live.
  return server ? serverInfo : desktopStatus
}

type LocalWebServer = ReturnType<typeof useLocalWebServerStatus>

interface StartTarget {
  host: string
  port: number
}

/** Direct access is off on this desktop: turn it on, asking first when it
 *  would listen on every interface (as the status bar does). */
function DirectOff({ web }: { web: LocalWebServer }) {
  const t = useTranslations("RemoteAccess.connect")
  const startErrorMessage = useWebServerStartErrorMessage()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState<StartTarget | null>(null)

  const start = async (target: StartTarget) => {
    setBusy(true)
    setError(null)
    const since = web.mark()
    try {
      // Host and port explicit (the ones just confirmed, or loopback); the
      // token is left to the backend, which uses the saved one.
      web.applySince(await startWebServer(target), since)
    } catch (e) {
      setError(startErrorMessage(e, target.port))
    } finally {
      setBusy(false)
    }
  }

  const turnOn = async () => {
    setBusy(true)
    setError(null)
    // Fresh, not what was read before: Settings may have switched the host
    // since, and a network-wide start must never slip through without its
    // confirmation.
    let target: StartTarget
    try {
      const saved = await getWebServiceConfig()
      target = {
        host: asWebServiceHost(saved.host),
        port: saved.port ?? DEFAULT_DIRECT_PORT,
      }
    } catch (e) {
      setError(startErrorMessage(e, DEFAULT_DIRECT_PORT))
      setBusy(false)
      return
    }
    setBusy(false)
    if (isLoopbackHost(target.host)) void start(target)
    else setPending(target)
  }

  return (
    <>
      <Unavailable
        icon={<Wifi />}
        title={t("directOffTitle")}
        detail={t("directOffDetail")}
      >
        <Button
          type="button"
          size="sm"
          disabled={busy}
          onClick={() => void turnOn()}
        >
          {t("turnOn")}
        </Button>
      </Unavailable>
      {error && (
        <p role="alert" className="text-xs break-words text-destructive">
          {error}
        </p>
      )}
      <AppDownloads />
      <AlertDialog
        open={pending !== null}
        onOpenChange={(next) => {
          if (!next) setPending(null)
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("confirmStartTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("confirmStartDescription", {
                address: pending ? `${pending.host}:${pending.port}` : "",
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                const target = pending
                setPending(null)
                if (target) void start(target)
              }}
            >
              {t("turnOn")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

/** Where the Codeg app adds a computer from: the QR code's link. */
export const DIRECT_PAIRING_LINK = "https://codeg.app/add"
/** At most this many addresses go into the QR code. */
export const MAX_DIRECT_PAIRING_URLS = 8

function base64UrlNoPad(text: string): string {
  const bytes = new TextEncoder().encode(text)
  let binary = ""
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")
}

/**
 * What the direct-access QR code holds for the Codeg app:
 * `https://codeg.app/add#d=<base64url(JSON)>` with
 * `{v:1, name, urls, code, exp}`, `urls` the base addresses best first (no
 * trailing slash) and `exp` the code's expiry in Unix seconds.
 */
export function directPairingLink(params: {
  name: string
  urls: string[]
  code: string
  /** Unix ms. */
  expiresAt: number
}): string {
  const urls: string[] = []
  for (const url of params.urls) {
    const base = url.replace(/\/+$/, "")
    if (base && !urls.includes(base)) urls.push(base)
  }
  const payload = {
    v: 1,
    name: params.name,
    urls: urls.slice(0, MAX_DIRECT_PAIRING_URLS),
    code: params.code,
    exp: Math.floor(params.expiresAt / 1000),
  }
  return `${DIRECT_PAIRING_LINK}#d=${base64UrlNoPad(JSON.stringify(payload))}`
}

interface ShownCode {
  generation: number
  code: string
  /** Unix ms, on the backend's clock (what the QR code says). */
  expiresAt: number
  /** `expiresAt` on this window's clock. */
  deadline: number
}

/** `next` replaces `shown` unless it is the same code or an older one. */
function newerCode(
  next: { generation: number; expiresAt: number },
  shown: ShownCode | null
): boolean {
  if (!shown) return true
  if (next.generation === shown.generation) return false
  return (
    next.expiresAt > shown.expiresAt ||
    (next.expiresAt === shown.expiresAt && next.generation > shown.generation)
  )
}

function isPairingCode(value: unknown): value is DirectPairingCode {
  if (!value || typeof value !== "object") return false
  const v = value as Partial<DirectPairingCode>
  return (
    typeof v.generation === "number" &&
    typeof v.code === "string" &&
    typeof v.expiresAt === "number"
  )
}

/**
 * Holds direct-access pairing open while `active`, renewing the lease, and
 * follows the code the backend arms (after a scan, on expiry, or for another
 * dialog: they all show the same one). A browser signed in as a device
 * confirms with the access token (`confirm`) and is not sent the code
 * events: it asks again when a device scanned the code.
 */
function useDirectPairing(active: boolean, confirm: SharedTokenConfirm["run"]) {
  const t = useTranslations("RemoteAccess.connect")
  const [holder] = useState(newPairingHolder)
  const [shown, setShown] = useState<ShownCode | null>(null)
  const [name, setName] = useState("")
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const sessionRef = useRef({ alive: false })
  const shownRef = useRef<ShownCode | null>(null)
  // Before anyone can see the code, and scan it.
  useLayoutEffect(() => {
    shownRef.current = shown
  })

  const take = useCallback((next: Omit<ShownCode, "deadline">) => {
    setShown((prev) =>
      newerCode(next, prev)
        ? { ...next, deadline: toLocalDeadline(next.expiresAt, Date.now()) }
        : prev
    )
  }, [])

  // `fresh`: a new code whatever this dialog shows (it was just opened, or
  // the code it shows ran out). Otherwise the backend only arms one when
  // this dialog does not show the armed code.
  const arm = useCallback(
    (session: { alive: boolean }, fresh: boolean): Promise<void> => {
      const known = fresh ? null : (shownRef.current?.generation ?? null)
      return Promise.resolve()
        .then(() => confirm((...o) => startDirectPairing(holder, known, ...o)))
        .then(
          (lease) => {
            if (!session.alive) {
              // Answered after the dialog closed: let go again, unless this
              // dialog holds pairing anew since.
              if (!sessionRef.current.alive) {
                void cancelDirectPairing(holder).catch(() => {})
              }
              return
            }
            setName(lease.name)
            if (lease.code) {
              take({
                generation: lease.generation,
                code: lease.code,
                expiresAt: lease.expiresAt,
              })
            }
            setError(null)
          },
          (e: unknown) => {
            if (session.alive) {
              setError(
                isSharedTokenCancel(e)
                  ? t("needsAccessToken")
                  : t("pairingFailed", { message: toErrorMessage(e) })
              )
            }
          }
        )
    },
    [t, holder, take, confirm]
  )

  useEffect(() => {
    if (!active) return
    const session = { alive: true }
    sessionRef.current = session
    void arm(session, true)
    const renew = setInterval(() => void arm(session, false), PAIRING_RENEW_MS)
    return () => {
      session.alive = false
      clearInterval(renew)
      void cancelDirectPairing(holder).catch(() => {})
    }
  }, [active, arm, holder])

  // A code armed for another dialog, or after a scan or expiry.
  useEffect(() => {
    if (!active) return
    let disposed = false
    const offs: (() => void)[] = []
    const keep = (unsubscribe: () => void) => {
      if (disposed) unsubscribe()
      else offs.push(unsubscribe)
    }
    void subscribe<unknown>(DIRECT_PAIRING_CODE_EVENT, (payload) => {
      if (isPairingCode(payload)) take(payload)
    })
      .then(keep)
      .catch(() => {})
    // A scan used the code up: a browser that is not sent the code events
    // (signed in as a device) asks for the one armed since.
    void subscribe<unknown>(DIRECT_APPROVAL_REQUESTED_EVENT, () => {
      void arm(sessionRef.current, false)
    })
      .then(keep)
      .catch(() => {})
    return () => {
      disposed = true
      for (const off of offs) off()
    }
  }, [active, take, arm])

  const regenerate = async () => {
    setBusy(true)
    setError(null)
    await arm(sessionRef.current, true)
    setBusy(false)
  }

  return { shown, name, error, busy, regenerate }
}

function DirectTab({ server, web }: { server: boolean; web: LocalWebServer }) {
  // The token confirmed once is used again for the renewals while the
  // dialog stays open (in memory only).
  const tokenConfirm = useSharedTokenConfirm({ remember: true })
  return (
    <>
      <DirectTabBody server={server} web={web} confirm={tokenConfirm.run} />
      {tokenConfirm.dialog}
    </>
  )
}

function DirectTabBody({
  server,
  web,
  confirm,
}: {
  server: boolean
  web: LocalWebServer
  confirm: SharedTokenConfirm["run"]
}) {
  const t = useTranslations("RemoteAccess.connect")
  const info = useDirectInfo(server, web.status)
  const [picked, setPicked] = useState("")
  const [manual, setManual] = useState(false)
  const on = server || Boolean(info)
  const pairing = useDirectPairing(on, confirm)
  const secondsLeft = useSecondsLeft(pairing.shown?.deadline ?? null)

  if (!server && info === undefined) {
    return <p className="text-sm text-muted-foreground">{t("loading")}</p>
  }
  if (!server && !info) return <DirectOff web={web} />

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
  // Left out for a browser signed in with its own device token: it is only
  // to be seen on the computer.
  const token = info ? (sharedTokenOf(info) ?? "") : ""
  const tokenHidden = Boolean(info) && !token

  const loopbackWarning = loopbackOnly && (
    <div className="flex items-start gap-2 rounded-lg bg-amber-500/10 px-2.5 py-2 text-xs text-amber-700 dark:text-amber-400">
      <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
      <span>{t("directLoopback", { address })}</span>
    </div>
  )

  if (!manual) {
    const shown = pairing.shown
    const expired = shown !== null && secondsLeft === 0
    const link =
      shown && choices.length > 0
        ? directPairingLink({
            name: pairing.name,
            urls: choices,
            code: shown.code,
            expiresAt: shown.expiresAt,
          })
        : null

    let footStatus: ReactNode
    if (pairing.error) {
      footStatus = (
        <span role="alert" className="min-w-0 text-xs text-destructive">
          {pairing.error}
        </span>
      )
    } else if (!link) {
      footStatus = (
        <span className="text-xs text-muted-foreground">{t("generating")}</span>
      )
    } else if (expired) {
      footStatus = (
        <span className="text-xs text-amber-700 dark:text-amber-400">
          {t("expired")}
        </span>
      )
    } else {
      footStatus = (
        <>
          <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
            <span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
            {t("waiting")}
          </span>
          <span className="text-xs text-muted-foreground tabular-nums">
            {t("renewsIn", { time: formatCountdown(secondsLeft) })}
          </span>
        </>
      )
    }

    return (
      <>
        {loopbackWarning}
        <DevicePane
          left={
            link ? (
              <QrCode value={link} label={t("qrDirectPairingLabel")}>
                {expired && (
                  <div className="absolute inset-0 grid content-center justify-items-center gap-2 rounded-xl bg-white/95 p-3 text-center text-xs text-neutral-900">
                    <span>{t("expired")}</span>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      className="border-neutral-200 bg-white text-neutral-900 hover:bg-neutral-100 hover:text-neutral-900 dark:border-neutral-200 dark:bg-white dark:hover:bg-neutral-100"
                      disabled={pairing.busy}
                      onClick={() => void pairing.regenerate()}
                    >
                      <RefreshCw />
                      {t("regenerate")}
                    </Button>
                  </div>
                )}
              </QrCode>
            ) : (
              <QrPlaceholder />
            )
          }
        >
          <Stepper
            current={0}
            steps={[
              {
                title: t("directScanSteps.scan.title"),
                detail: t("directScanSteps.scan.detail"),
              },
              {
                title: t("directScanSteps.allow.title"),
                detail: t("directScanSteps.allow.detail"),
              },
              {
                title: t("directScanSteps.done.title"),
                detail: t("directScanSteps.done.detail"),
              },
            ]}
          />
        </DevicePane>
        <AppDownloads />
        <DialogFooterBar>
          {footStatus}
          <span className="grow" />
          {pairing.error && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={pairing.busy}
              onClick={() => void pairing.regenerate()}
            >
              <RefreshCw />
              {t("retry")}
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => setManual(true)}
          >
            <KeyRound />
            {t("addManually")}
          </Button>
        </DialogFooterBar>
      </>
    )
  }

  return (
    <>
      {loopbackWarning}
      <DevicePane
        left={
          address ? (
            <QrCode value={address} label={t("qrAddressLabel")} />
          ) : (
            <QrPlaceholder />
          )
        }
      >
        <Stepper
          current={-1}
          steps={[
            {
              title: t("directSteps.network.title"),
              detail: t("directSteps.network.detail"),
            },
            {
              title: t("directSteps.open.title"),
              detail: t.rich("directSteps.open.detail", {
                address: linkHost(address),
                code: codeChunk,
              }),
            },
            {
              title: t("directSteps.token.title"),
              detail: t("directSteps.token.detail"),
            },
          ]}
        />
      </DevicePane>
      <AppDownloads />
      <DialogFooterBar>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={() => setManual(false)}
        >
          {t("scanInstead")}
        </Button>
        {choices.length > 1 && (
          <>
            <span className="text-xs text-muted-foreground">
              {t("address")}
            </span>
            <Select value={address} onValueChange={setPicked}>
              <SelectTrigger
                size="sm"
                aria-label={t("address")}
                className="w-[200px] font-mono text-xs"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent position="popper" align="start">
                {choices.map((a) => (
                  <SelectItem key={a} value={a} className="font-mono text-xs">
                    {linkHost(a)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </>
        )}
        <span className="grow" />
        {address && <CopyButton text={address} label={t("copyAddress")} />}
        {token && (
          <CopyButton text={token} label={t("copyToken")} icon={<KeyRound />} />
        )}
        {tokenHidden && (
          <span className="text-xs text-muted-foreground">
            {t("tokenOnComputer")}
          </span>
        )}
      </DialogFooterBar>
    </>
  )
}

/** A scanned device's request, answered inside this dialog. */
function InlineApproval({
  request,
  queued,
  onDecided,
  onManageDevices,
}: {
  request: PendingApproval
  queued: number
  onDecided: (id: string, allowed: boolean) => void
  onManageDevices: () => void
}) {
  const { busy, error, decide, tokenDialog } = useApprovalDecision(
    request,
    onDecided
  )
  return (
    <>
      {tokenDialog}
      <ApprovalHeader />
      <ApprovalPane request={request} />
      <ApprovalNotices request={request} error={error} />
      <ApprovalFooter
        request={request}
        queued={queued}
        busy={busy}
        onDecide={(allow) => void decide(allow)}
        onManageDevices={onManageDevices}
      />
    </>
  )
}

function Added({
  device,
  onAgain,
  onClose,
}: {
  device: string
  onAgain: () => void
  onClose: () => void
}) {
  const t = useTranslations("RemoteAccess.connect")
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("addedTitle", { device })}</DialogTitle>
        <DialogDescription className="text-[13px]">
          {t("addedDescription")}
        </DialogDescription>
      </DialogHeader>
      <div className="grid justify-items-center pt-2 pb-1">
        <span className="grid size-14 place-items-center rounded-[calc(var(--radius)*2.8)] bg-emerald-500/15 text-emerald-700 dark:text-emerald-400">
          <Check className="size-6" />
        </span>
      </div>
      <DialogFooterBar>
        <span className="grow" />
        <Button type="button" variant="outline" onClick={onAgain}>
          {t("addAnother")}
        </Button>
        <Button type="button" onClick={onClose}>
          {t("finish")}
        </Button>
      </DialogFooterBar>
    </>
  )
}

function ConnectDeviceBody({
  defaultTab,
  onLockChange,
  onClose,
}: {
  defaultTab?: ConnectDeviceTab
  /** A request is being answered: the dialog cannot be dismissed. */
  onLockChange: (locked: boolean) => void
  onClose: () => void
}) {
  const t = useTranslations("RemoteAccess.connect")
  const [server] = useState(() => !isDesktop())
  const { status } = useRelayStatus()
  const web = useLocalWebServerStatus()
  const [chosen, setChosen] = useState<ConnectDeviceTab | null>(
    defaultTab ?? null
  )
  /** The device just allowed here, while "added" shows. */
  const [added, setAdded] = useState<string | null>(null)

  const relayReady = canPairThroughRelay(status)
  const directReady = server || Boolean(web.status)
  // Until a tab is picked, open the one that works (relay first).
  const tab: ConnectDeviceTab =
    chosen ?? (!relayReady && directReady ? "direct" : "relay")

  // Requests are answered here rather than in the global dialog: it is
  // where the person who just showed the code is looking. A relay device's
  // while the relay tab shows; a device that scanned the direct-access code
  // always (its code is only armed while a dialog like this one is open).
  const onRelay = tab === "relay"
  useInlineApprovalSurface("relay", onRelay)
  useInlineApprovalSurface("direct", true)
  const { queue, markAnswered, setAside } = useApprovalQueue()
  const mine = queue.filter((r) => r.kind === "direct" || onRelay)
  const request = added === null ? (mine[0] ?? null) : null
  const locked = request !== null

  useEffect(() => {
    onLockChange(locked)
  }, [locked, onLockChange])
  useEffect(() => () => onLockChange(false), [onLockChange])

  const overlay = request !== null || added !== null

  return (
    <>
      {request ? (
        <InlineApproval
          key={request.id}
          request={request}
          queued={mine.length - 1}
          onDecided={(id, allowed) => {
            markAnswered(id)
            if (allowed) setAdded(request.deviceName)
          }}
          onManageDevices={() => {
            // The device list is behind this dialog: set the request aside
            // and get out of its way.
            setAside(request.id)
            onClose()
          }}
        />
      ) : added !== null ? (
        <Added
          device={added}
          onAgain={() => setAdded(null)}
          onClose={onClose}
        />
      ) : (
        <DialogHeader>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription className="text-[13px]">
            {t("description")}
          </DialogDescription>
        </DialogHeader>
      )}
      {/* Kept mounted (only hidden) under a request and "added", so this
          dialog's hold on pairing carries on, and "Add another" is back on
          the code at once. */}
      <Tabs
        value={tab}
        onValueChange={(value) => setChosen(value as ConnectDeviceTab)}
        hidden={overlay}
        className="gap-4"
      >
        <TabsList className="w-full">
          {/* Long labels (some languages) shorten rather than overflow. */}
          <TabsTrigger value="relay" className="min-w-0">
            <SrnRingIcon className="size-3.5" />
            <span className="truncate">{t("tabRelay")}</span>
          </TabsTrigger>
          <TabsTrigger value="direct" className="min-w-0">
            <Wifi />
            <span className="truncate">{t("tabDirect")}</span>
          </TabsTrigger>
        </TabsList>
        <TabsContent value="relay" className="flex flex-col gap-4">
          <RelayTab status={status} />
        </TabsContent>
        <TabsContent value="direct" className="flex flex-col gap-4">
          <DirectTab server={server} web={web} />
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
  const { open, onOpenChange } = props
  /** A request is up: only an answer moves on (as in the global dialog). */
  const [locked, setLocked] = useState(false)
  const keepOpen = (event: Event) => {
    if (locked) event.preventDefault()
  }
  const close = useCallback(() => onOpenChange(false), [onOpenChange])

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next && locked) return
        onOpenChange(next)
      }}
    >
      <DialogContent
        showCloseButton={!locked}
        closeButtonClassName="top-3.5 right-3.5"
        onEscapeKeyDown={keepOpen}
        onPointerDownOutside={keepOpen}
        onInteractOutside={keepOpen}
        className={DEVICE_DIALOG_CLASS}
      >
        {/* Mounted only while open: opening holds pairing open, closing
            lets go of it. */}
        {open && (
          <ConnectDeviceBody
            defaultTab={props.defaultTab}
            onLockChange={setLocked}
            onClose={close}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}
