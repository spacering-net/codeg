"use client"

/**
 * Remote access, bottom-right of the workspace: whether other devices can
 * reach this Codeg right now, by direct access (the web service) or through
 * a relay, and how many are using it. A passive signal first — the glyph is
 * green while some method is up, amber (with a dot) while one is switched on
 * but needs attention (its port taken, SpaceRing wanting a sign-in, a relay
 * refusing its key, no relay reachable), and the number beside it counts the
 * devices in remote use.
 *
 * The popover says in one line how far this Codeg reaches, offers the fix
 * for a problem right where it is said (signing in to SpaceRing happens in
 * place), lists the devices in use, and switches each method on its own —
 * SpaceRing, every self-hosted relay and direct access, as Settings does.
 *
 * Shown in the desktop's own windows and, since codeg-server has relays and
 * devices too, to a browser on codeg-server's direct access (which cannot
 * switch direct access off from under itself). Not in a remote-desktop
 * window, whose calls go to another server, nor inside the relay Shell.
 *
 * Starting direct access so it listens on every interface asks first: it
 * puts the terminals and agents within reach of the local network, behind
 * the access token. A loopback-only start, and every stop, just happen.
 */

import { useCallback, useEffect, useState, type ReactNode } from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  Check,
  Copy,
  Laptop,
  MonitorSmartphone,
  QrCode,
  Server,
  Settings2,
  TriangleAlert,
  Wifi,
} from "lucide-react"
import { toast } from "sonner"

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
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { Switch } from "@/components/ui/switch"
import { ConnectDeviceDialog } from "@/components/remote-access/connect-device-dialog"
import { DeviceKindIcon } from "@/components/remote-access/device-kind-icon"
import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { openRemoteAccessSettings } from "@/components/remote-access/helpers"
import {
  isLoopbackAddress,
  linkProblem,
  preferredAddress,
  relayProblem,
  summarizeRemoteAccess,
  type DirectAccessState,
  type RemoteAccessSummary,
} from "@/components/remote-access/summary"
import {
  isRegionUnsetError,
  regionName,
} from "@/components/settings/remote-access/region-text"
import {
  linkStateText,
  linkTone,
  relayCommandErrorMessage,
  srnEnableErrorMessage,
  type StatusTone,
  type Translate,
} from "@/components/settings/remote-access/relay-text"
import { useSrnSwitch } from "@/components/settings/remote-access/use-srn-switch"
import { SrnRingIcon } from "@/components/srn-ring-icon"
import { useCopiedFlag } from "@/hooks/use-copied-flag"
import {
  getWebServiceConfig,
  probeWebServicePort,
  startWebServer,
  stopWebServer,
  type WebServerInfo,
  type WebServiceConfig,
  type WebServiceHost,
} from "@/lib/api"
import { formatTimeAgo } from "@/lib/relative-time"
import { setRelaySrnEnabled, updateOwnRelay } from "@/lib/remote-access/api"
import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"
import {
  hasRemoteAccessUi,
  useDirectAccessClients,
  useDirectDevices,
  useRelayDevices,
  useRelayStatus,
} from "@/lib/remote-access/use-remote-access"
import { isDesktop } from "@/lib/transport"
import { useNow } from "@/lib/usage-limits/use-now"
import { asWebServiceHost, isLoopbackHost } from "@/lib/web-service/hosts"
import {
  useWebServerStartErrorMessage,
  webServerErrorCode,
} from "@/lib/web-service/start-error"
import { useLocalWebServerStatus } from "@/lib/web-service/use-local-web-server-status"
import { copyTextToClipboard, cn } from "@/lib/utils"

const DEFAULT_PORT = 3080

const TRIGGER_TONE: Record<RemoteAccessSummary["tone"], string> = {
  online: "text-emerald-700 dark:text-emerald-400",
  warning: "text-amber-700 dark:text-amber-400",
  idle: "hover:text-foreground",
}

const DOT_CLASS: Record<StatusTone, string> = {
  ok: "bg-emerald-500",
  busy: "animate-pulse bg-sky-500",
  warn: "bg-amber-500",
  error: "bg-red-500",
  off: "bg-muted-foreground/45",
}

/** Where a start from here binds — decided once, from a fresh read of the
 *  saved settings, and then passed to the start verbatim, so what the
 *  confirmation names is exactly what gets bound. */
interface StartTarget {
  host: WebServiceHost
  port: number
}

/** A start from this window that failed, until the next start or stop. */
interface StartFailure {
  reason: "port_in_use" | "start_failed"
  port: number
}

/** What the problem note says and which fix it offers. */
type Problem =
  | { kind: "srn_sign_in" }
  | { kind: "srn_scope" }
  /** A relay stopped (or never came up) for a reason only Settings fixes. */
  | { kind: "relay"; link: RelayLinkStatus }
  /** Relays switched on, none usable, and no link says why. */
  | { kind: "no_relay" }
  | { kind: "direct"; reason: StartFailure["reason"]; port: number }

function directState(
  server: boolean,
  status: WebServerInfo | null | undefined,
  failure: StartFailure | null,
  blockedPort: number | null
): DirectAccessState {
  if (server) return { kind: "server" }
  if (status) {
    return { kind: "running", bindHost: status.bindHost, port: status.port }
  }
  if (failure) return { kind: "problem", ...failure }
  if (blockedPort === null) return { kind: "off" }
  return { kind: "problem", reason: "port_in_use", port: blockedPort }
}

/** The one problem the note shows: SpaceRing first (fixable in place), then
 *  the self-hosted relays, then direct access. */
function primaryProblem(
  relay: RelayStatus | null | undefined,
  direct: DirectAccessState
): Problem | null {
  if (relay) {
    for (const link of relay.links) {
      const problem = linkProblem(link, relay)
      if (problem === "srn_sign_in") return { kind: "srn_sign_in" }
      if (problem === "srn_scope") return { kind: "srn_scope" }
      if (problem) return { kind: "relay", link }
    }
    if (relayProblem(relay) === "no_relay") {
      const failing = relay.links.find((l) => l.enabled && l.error !== null)
      return failing ? { kind: "relay", link: failing } : { kind: "no_relay" }
    }
  }
  if (direct.kind === "problem") {
    return { kind: "direct", reason: direct.reason, port: direct.port }
  }
  return null
}

/** `RemoteAccessSettings` with a key built at run time, for the relay
 *  helpers shared with the settings page. */
function useSettingsT(): Translate {
  const t = useTranslations("RemoteAccessSettings")
  return useCallback(
    (key: string, values?: Record<string, string | number>) =>
      t(key as Parameters<typeof t>[0], values),
    [t]
  )
}

function Dot({ tone }: { tone: StatusTone }) {
  return (
    <span
      aria-hidden="true"
      data-tone={tone}
      className={cn("size-1.5 shrink-0 rounded-full", DOT_CLASS[tone])}
    />
  )
}

/** The 32px icon box every popover row and the header share (16px glyph),
 *  with an optional status dot on its corner. */
const ICON_BOX =
  "relative grid size-8 shrink-0 place-items-center rounded-[calc(var(--radius)*0.9)] [&>svg:not([class*='size-'])]:size-4"

/** The padding of every block of the popover: header, sections, footer. */
const BLOCK = "px-3.5 py-3"

function IconBox({ children, dot }: { children: ReactNode; dot?: boolean }) {
  return (
    <span className={cn(ICON_BOX, "bg-muted text-muted-foreground")}>
      {children}
      {dot ? (
        <span
          aria-hidden="true"
          className="absolute -right-0.5 -bottom-0.5 size-1.5 rounded-full bg-emerald-500 ring-2 ring-popover"
        />
      ) : null}
    </span>
  )
}

function Row({
  icon,
  title,
  children,
  control,
}: {
  icon: ReactNode
  title: ReactNode
  children: ReactNode
  control?: ReactNode
}) {
  return (
    <div className="flex min-h-[34px] items-center gap-2.5 py-0.5">
      {icon}
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 items-center gap-1.5 text-[12.5px] leading-[18px] font-medium">
          {title}
        </div>
        <div className="flex min-w-0 items-center gap-[5px] text-[11.5px] leading-4 text-muted-foreground">
          {children}
        </div>
      </div>
      {control ? (
        <div className="flex shrink-0 items-center">{control}</div>
      ) : null}
    </div>
  )
}

function Section({
  caption,
  meta,
  children,
}: {
  caption: string
  meta?: ReactNode
  children: ReactNode
}) {
  return (
    <div className={cn("grid gap-1 border-t", BLOCK)}>
      <div className="mb-0.5 flex items-center justify-between text-[11px] font-medium text-muted-foreground">
        <span>{caption}</span>
        {meta !== undefined ? (
          <span className="tabular-nums">{meta}</span>
        ) : null}
      </div>
      {children}
    </div>
  )
}

function CopyAddress({ address }: { address: string }) {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const [copied, markCopied] = useCopiedFlag()
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-xs"
      className="size-5 shrink-0 text-muted-foreground"
      onClick={async () => {
        if (await copyTextToClipboard(address)) markCopied()
      }}
      aria-label={t("copyAddress")}
      title={t("copyAddress")}
    >
      {copied ? (
        <Check className="size-3 text-emerald-500" />
      ) : (
        <Copy className="size-3" />
      )}
    </Button>
  )
}

function DeviceIcon({ userAgent }: { userAgent: string }) {
  return (
    <IconBox dot>
      <DeviceKindIcon userAgent={userAgent} />
    </IconBox>
  )
}

/** Devices in remote use right now, or nothing when none is. Mounted only
 *  while the popover is open, so the device lists are read only when
 *  someone looks. */
function DevicesInUse({
  relay,
  directOnline,
  directClients,
}: {
  relay: RelayStatus | null | undefined
  directOnline: boolean
  directClients: number
}) {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const locale = useLocale()
  const now = useNow(60_000)
  const { devices: relayDevices } = useRelayDevices()
  const { devices: directDevices } = useDirectDevices()

  const ago = (at: number | null) =>
    at === null ? null : formatTimeAgo(at, now, locale)
  const line = (...parts: Array<string | null>) =>
    parts.filter((part): part is string => Boolean(part)).join(" · ")
  const relayName = (id: string | null) => {
    const link = relay?.links.find((l) => l.id === id)
    if (!link) return null
    return link.kind === "srn" ? t("spaceRing") : link.name
  }

  const rows: ReactNode[] = []
  let count = 0
  /** Device groups already listed: a phone connected both ways is one. */
  const listedGroups = new Set<string>()
  if (relay?.enabled) {
    for (const device of relayDevices ?? []) {
      if (!device.online) continue
      if (device.group) listedGroups.add(device.group)
      const via = relayName(device.viaRelayId)
      count += 1
      rows.push(
        <Row
          key={`relay-${device.id}`}
          icon={<DeviceIcon userAgent={device.userAgent} />}
          title={<span className="truncate">{device.name}</span>}
        >
          <span className="truncate">
            {line(
              via ? t("viaRelay", { relay: via }) : null,
              ago(device.lastSeenAt)
            )}
          </span>
        </Row>
      )
    }
  }
  if (directOnline) {
    const online = (directDevices ?? []).filter((d) => d.online)
    for (const device of online) {
      if (device.group && listedGroups.has(device.group)) continue
      count += 1
      rows.push(
        <Row
          key={`direct-${device.id}`}
          icon={<DeviceIcon userAgent={device.userAgent} />}
          title={<span className="truncate">{device.name}</span>}
        >
          <span className="truncate">
            {line(
              t("direct"),
              device.current ? t("thisDevice") : ago(device.lastSeenAt)
            )}
          </span>
        </Row>
      )
    }
    // Browsers this Codeg does not list one by one (the list is full, or
    // it could not be read): one row for all of them.
    if (online.length === 0 && directClients > 0) {
      count += directClients
      rows.push(
        <Row
          key="direct-browsers"
          icon={
            <IconBox dot>
              <Laptop />
            </IconBox>
          }
          title={t("browsers", { count: directClients })}
        >
          {t("direct")}
        </Row>
      )
    }
  }

  if (rows.length === 0) return null
  return (
    <Section caption={t("inUse")} meta={count}>
      {rows}
    </Section>
  )
}

export function StatusBarRemoteAccess() {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const st = useSettingsT()
  const locale = useLocale()
  const startErrorMessage = useWebServerStartErrorMessage()
  const [visible] = useState(hasRemoteAccessUi)
  // A browser here is on codeg-server's direct access: it is always on, and
  // not this window's to stop.
  const [server] = useState(() => !isDesktop())
  const { status, refresh, mark, applySince } = useLocalWebServerStatus()
  const { status: relay, refresh: refreshRelay } = useRelayStatus()
  const directClients = useDirectAccessClients()

  const [open, setOpen] = useState(false)
  const [connectOpen, setConnectOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [srnBusy, setSrnBusy] = useState(false)
  const [ownBusy, setOwnBusy] = useState<string | null>(null)
  // SpaceRing sign-in started here, shared with Settings: it waits for the
  // account, ends when the sign-in is declined or lapses, and (for "turn on
  // with SpaceRing") switches SpaceRing on once the account is signed in.
  const srnSwitchCtl = useSrnSwitch(relay, refreshRelay)
  // A browser signed in as a device confirms these with the access token.
  const tokenConfirm = useSharedTokenConfirm()
  // Choosing the first region is Settings' dialog.
  const wantsRegion = srnSwitchCtl.choosingRegion
  const { setChoosingRegion } = srnSwitchCtl
  useEffect(() => {
    if (!wantsRegion) return
    setChoosingRegion(false)
    openRemoteAccessSettings({ chooseRegion: true })
  }, [wantsRegion, setChoosingRegion])
  const [failure, setFailure] = useState<StartFailure | null>(null)
  /** Direct access was left on, but its port is taken by something else. */
  const [blockedPort, setBlockedPort] = useState<number | null>(null)
  /** The network-wide start awaiting confirmation. */
  const [pending, setPending] = useState<StartTarget | null>(null)

  // Stopped although it was left on (so Codeg tried to start it at launch):
  // say so if the port is why. A stop by the person clears `autoStart`, so
  // this re-check after each stop then claims nothing.
  const stopped = !server && status === null
  useEffect(() => {
    if (!stopped) return
    let alive = true
    void (async () => {
      let config: WebServiceConfig
      try {
        config = await getWebServiceConfig()
      } catch {
        return
      }
      if (!alive) return
      if (!config.autoStart) {
        setBlockedPort(null)
        return
      }
      const port = config.port ?? DEFAULT_PORT
      try {
        const probe = await probeWebServicePort(port)
        if (alive) setBlockedPort(probe.state === "occupied" ? port : null)
      } catch {
        // Unknown: claim nothing.
      }
    })()
    return () => {
      alive = false
    }
  }, [stopped])

  // Direct access came up (from here, Settings or another window): an
  // earlier failed start from here no longer says anything.
  if (status && failure) setFailure(null)

  if (!visible) return null
  // The desktop waits for its first answer, so the glyph never flashes
  // grey before turning green.
  if (!server && status === undefined) return null

  const direct = directState(server, status, failure, blockedPort)
  const summary = summarizeRemoteAccess({ direct, relay, directClients })
  const running = status ?? null
  const problem =
    summary.tone === "warning" ? primaryProblem(relay, direct) : null
  const srnLink = relay?.links.find((l) => l.kind === "srn") ?? null
  const ownLinks = relay?.links.filter((l) => l.kind === "own") ?? []
  const isOff = direct.kind === "off" && !summary.relayOn

  const openSettings = () => {
    setOpen(false)
    openRemoteAccessSettings()
  }
  /** Settings, with SpaceRing's region dialog open (which then turns
   *  SpaceRing on). */
  const chooseRegion = () => {
    setOpen(false)
    openRemoteAccessSettings({ chooseRegion: true })
  }

  const handleOpenChange = (next: boolean) => {
    setOpen(next)
    if (!next) return
    void refresh()
    void refreshRelay()
  }

  const start = async (target: StartTarget) => {
    setBusy(true)
    const since = mark()
    try {
      // Host and port explicit (the ones just confirmed, or loopback); the
      // token is left to the backend, which uses the saved one.
      applySince(
        await startWebServer({ host: target.host, port: target.port }),
        since
      )
      setFailure(null)
    } catch (e) {
      const inUse = webServerErrorCode(e) === "web_server.port_in_use"
      setFailure({
        reason: inUse ? "port_in_use" : "start_failed",
        port: target.port,
      })
      toast.error(startErrorMessage(e, target.port))
    } finally {
      setBusy(false)
    }
  }

  const stop = async () => {
    setBusy(true)
    const since = mark()
    try {
      await stopWebServer()
      applySince(null, since)
      setFailure(null)
    } catch {
      toast.error(t("stopFailed"))
    } finally {
      setBusy(false)
    }
  }

  const handleStart = async () => {
    setBusy(true)
    // Fresh, not what was read before: Settings may have switched the host
    // since, and a network-wide start must never slip through without its
    // confirmation.
    let saved: WebServiceConfig
    try {
      saved = await getWebServiceConfig()
    } catch (e) {
      toast.error(startErrorMessage(e, DEFAULT_PORT))
      setBusy(false)
      return
    }
    setBusy(false)
    const target: StartTarget = {
      host: asWebServiceHost(saved.host),
      port: saved.port ?? DEFAULT_PORT,
    }
    if (isLoopbackHost(target.host)) void start(target)
    else setPending(target)
  }

  /** Signs this Codeg's own account in to SpaceRing — the one the hosted
   *  relay uses. Called straight from the click: on the web the sign-in
   *  opens its tab within it. */
  const signIn = () => srnSwitchCtl.signIn(false)

  const toggleSrn = async (enabled: boolean) => {
    // The first time on, a region is chosen first: Settings asks for it.
    if (enabled && relay?.srnRegion.selectedState === "unset") {
      chooseRegion()
      return
    }
    setSrnBusy(true)
    try {
      await tokenConfirm.run((...o) => setRelaySrnEnabled(enabled, ...o))
    } catch (e) {
      // The status read here may predate the region being forgotten.
      if (isSharedTokenCancel(e)) return
      if (enabled && isRegionUnsetError(e)) chooseRegion()
      else if (enabled) toast.error(srnEnableErrorMessage(e, st))
      else toast.error(relayCommandErrorMessage(e, st))
    } finally {
      setSrnBusy(false)
      void refreshRelay()
    }
  }

  const toggleOwn = async (link: RelayLinkStatus, enabled: boolean) => {
    setOwnBusy(link.id)
    try {
      await tokenConfirm.run((...o) =>
        updateOwnRelay({ id: link.id, enabled }, ...o)
      )
    } catch (e) {
      if (isSharedTokenCancel(e)) return
      toast.error(relayCommandErrorMessage(e, st))
    } finally {
      setOwnBusy(null)
      void refreshRelay()
    }
  }

  /** "Turn on with SpaceRing": signs in first when needed, and leaves the
   *  region to Settings when none was chosen yet. */
  const enableWithSrn = () => {
    if (!relay) {
      openSettings()
      return
    }
    if (!relay.srn.signedIn || relay.srn.needsScope) {
      srnSwitchCtl.signIn(true)
      return
    }
    void toggleSrn(true)
  }

  // ── Head ────────────────────────────────────────────────────────────
  const srnRegionName = (() => {
    const region = relay?.srnRegion
    const chosen = region?.regions.find((r) => r.id === region.selected)
    return chosen ? regionName(chosen, locale) : (srnLink?.region ?? null)
  })()

  let headline: string
  if (isOff) headline = t("status.off")
  else if (summary.relayOnline) headline = t("status.anyNetwork")
  else if (summary.directOnline) headline = t("status.directOnly")
  else headline = t("status.unreachable")

  const problemName = (() => {
    if (!problem) return null
    switch (problem.kind) {
      case "srn_sign_in":
      case "srn_scope":
        return t("srnRelay")
      case "relay":
        return problem.link.kind === "srn" ? t("srnRelay") : problem.link.name
      case "no_relay":
        return t("relays")
      case "direct":
        return t("direct")
    }
  })()

  const inUseNames: string[] = []
  if (relay) {
    for (const link of relay.links) {
      if (!link.enabled || link.state !== "online") continue
      inUseNames.push(
        link.kind === "srn"
          ? srnRegionName
            ? t("srnWithRegion", { region: srnRegionName })
            : t("spaceRing")
          : link.name
      )
    }
  }
  if (summary.directOnline) inUseNames.push(t("direct"))

  let subline: string | null
  if (isOff) subline = t("offHint")
  else if (problemName) subline = t("attention", { name: problemName })
  else if (inUseNames.length > 0) subline = inUseNames.join(" · ")
  else if (summary.relayOn) subline = t("connecting")
  else subline = null

  const headTone = problem ? "warn" : summary.tone === "online" ? "ok" : "off"

  // ── Problem note ────────────────────────────────────────────────────
  let note: { text: string; fix: ReactNode } | null = null
  if (problem) {
    const fixButton = (
      label: string,
      onClick: () => void,
      disabled = false
    ) => (
      <Button
        size="xs"
        className="shrink-0"
        disabled={disabled}
        onClick={onClick}
      >
        {label}
      </Button>
    )
    switch (problem.kind) {
      case "srn_sign_in":
        note = {
          text: t("problem.srnSignedOut"),
          fix: fixButton(t("fix.signInAgain"), signIn, srnSwitchCtl.busy),
        }
        break
      case "srn_scope":
        note = {
          text: t("problem.srnScope"),
          fix: fixButton(t("fix.reauthorize"), signIn, srnSwitchCtl.busy),
        }
        break
      case "relay":
        note = {
          text: t("problem.relay", {
            name:
              problem.link.kind === "srn" ? t("spaceRing") : problem.link.name,
            reason: linkStateText(problem.link, st),
          }),
          fix: fixButton(t("fix.openSettings"), openSettings),
        }
        break
      case "no_relay":
        note = {
          text: t("problem.noRelay"),
          fix: fixButton(t("fix.openSettings"), openSettings),
        }
        break
      case "direct":
        note =
          problem.reason === "port_in_use"
            ? {
                text: t("problem.portInUse", { port: problem.port }),
                fix: fixButton(t("fix.changePort"), openSettings),
              }
            : {
                text: t("problem.startFailed"),
                fix: fixButton(t("fix.openSettings"), openSettings),
              }
        break
    }
  }

  // ── Methods ─────────────────────────────────────────────────────────
  let srnRow: ReactNode = null
  if (relay) {
    const enabled = srnLink?.enabled ?? false
    const { srn } = relay
    let meta: ReactNode
    let control: ReactNode
    const accountButton = (label: string) => (
      <Button
        size="xs"
        variant="outline"
        disabled={srnSwitchCtl.busy}
        onClick={signIn}
      >
        {label}
      </Button>
    )
    const srnSwitch = (
      <Switch
        aria-label={t("srnRelay")}
        checked={enabled}
        disabled={srnBusy}
        onCheckedChange={(next) => void toggleSrn(next)}
      />
    )
    if (isOff && !enabled) {
      // Nothing is on yet: say what SpaceRing offers, not its state.
      meta = <span className="truncate">{t("srnHint")}</span>
      control = !srn.signedIn
        ? accountButton(t("signIn"))
        : srn.needsScope
          ? accountButton(t("fix.reauthorize"))
          : srnSwitch
    } else if (!srn.signedIn) {
      meta = (
        <>
          <Dot tone={enabled ? "warn" : "off"} />
          <span className="truncate">
            {enabled ? t("srnSignInAgain") : t("srnSignedOut")}
          </span>
        </>
      )
      // Switched on, it can still be switched off; the note offers the
      // sign-in.
      control = enabled ? srnSwitch : accountButton(t("signIn"))
    } else if (srn.needsScope) {
      meta = (
        <>
          <Dot tone={enabled ? "warn" : "off"} />
          <span className="truncate">{t("srnNeedsScope")}</span>
        </>
      )
      control = enabled ? srnSwitch : accountButton(t("fix.reauthorize"))
    } else {
      if (!srnLink || !enabled) {
        meta = (
          <>
            <Dot tone="off" />
            {t("off")}
          </>
        )
      } else if (srnLink.state === "online") {
        meta = (
          <>
            <Dot tone="ok" />
            <span className="truncate">
              {srnRegionName
                ? t("onlineIn", { region: srnRegionName })
                : t("online")}
            </span>
          </>
        )
      } else {
        meta = (
          <>
            <Dot tone={linkTone(srnLink)} />
            <span
              className="truncate"
              title={srnLink.error?.message || undefined}
            >
              {linkStateText(srnLink, st)}
            </span>
          </>
        )
      }
      control = srnSwitch
    }
    srnRow = (
      <Row
        icon={
          <IconBox>
            <SrnRingIcon className="size-[15px]" />
          </IconBox>
        }
        title={
          <>
            <span className="truncate">{t("srnRelay")}</span>
            {isOff ? (
              <span className="inline-flex h-[18px] shrink-0 items-center rounded-4xl bg-muted px-2 text-[11px] font-medium text-muted-foreground">
                {t("recommended")}
              </span>
            ) : null}
          </>
        }
        control={control}
      >
        {meta}
      </Row>
    )
  }

  const ownRows = ownLinks.map((link) => (
    <Row
      key={link.id}
      icon={
        <IconBox>
          <Server />
        </IconBox>
      }
      title={<span className="truncate">{link.name}</span>}
      control={
        <Switch
          aria-label={link.name}
          checked={link.enabled}
          disabled={ownBusy === link.id}
          onCheckedChange={(next) => void toggleOwn(link, next)}
        />
      }
    >
      <Dot tone={linkTone(link)} />
      <span className="truncate" title={link.error?.message || undefined}>
        {linkStateText(link, st)}
      </span>
    </Row>
  ))

  let directMeta: ReactNode
  if (direct.kind === "server") {
    directMeta = (
      <>
        <Dot tone="ok" />
        <span className="truncate">{t("directServer")}</span>
      </>
    )
  } else if (direct.kind === "running" && running) {
    const address =
      preferredAddress(running.addresses) ??
      `${running.bindHost}:${running.port}`
    directMeta = (
      <>
        <Dot tone="ok" />
        <code className="min-w-0 truncate select-all">
          {address.replace(/^https?:\/\//, "")}
        </code>
        {isLoopbackAddress(running.bindHost) ? (
          <span className="shrink-0">{t("localOnly")}</span>
        ) : null}
        <CopyAddress address={address} />
      </>
    )
  } else if (direct.kind === "problem") {
    directMeta = (
      <>
        <Dot tone="warn" />
        <span className="truncate">
          {direct.reason === "port_in_use"
            ? t("portInUse", { port: direct.port })
            : t("startFailed")}
        </span>
      </>
    )
  } else if (isOff) {
    directMeta = <span className="truncate">{t("directHint")}</span>
  } else {
    directMeta = (
      <>
        <Dot tone="off" />
        {t("off")}
      </>
    )
  }

  const directRow = (
    <Row
      icon={
        <IconBox>
          <Wifi />
        </IconBox>
      }
      title={t("direct")}
      control={
        server ? null : (
          <Switch
            aria-label={t("direct")}
            checked={running !== null}
            disabled={busy}
            onCheckedChange={(next) => void (next ? handleStart() : stop())}
          />
        )
      }
    >
      {directMeta}
    </Row>
  )

  // ── Trigger tooltip ─────────────────────────────────────────────────
  const tooltipParts = [t("title"), headline]
  if (summary.devices > 0) {
    tooltipParts.push(t("tooltipDevices", { count: summary.devices }))
  }
  if (summary.tone === "warning") tooltipParts.push(t("tooltipProblem"))
  const tooltip = tooltipParts.join(" · ")

  const canConnect = summary.directOnline || summary.relayOnline

  return (
    <>
      <Popover open={open} onOpenChange={handleOpenChange}>
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label={t("title")}
            title={tooltip}
            data-tone={summary.tone}
            className={cn(
              "relative flex items-center gap-1 rounded-md px-[5px] py-0.5 transition-colors hover:bg-muted",
              TRIGGER_TONE[summary.tone]
            )}
          >
            <MonitorSmartphone className="size-3.5" />
            {summary.devices > 0 && (
              <span
                data-testid="remote-access-device-count"
                className="text-[11px] tabular-nums"
              >
                {summary.devices}
              </span>
            )}
            {summary.tone === "warning" && (
              <span
                aria-hidden="true"
                data-testid="remote-access-problem-dot"
                className="absolute top-0 right-px size-1.5 rounded-full bg-amber-500"
              />
            )}
          </button>
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="end"
          className="w-[348px] gap-0 overflow-hidden rounded-2xl p-0"
        >
          <div className={cn("flex items-center gap-2.5", BLOCK)}>
            <span
              data-tone={headTone}
              className={cn(
                ICON_BOX,
                headTone === "ok" &&
                  "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400",
                headTone === "warn" &&
                  "bg-amber-500/15 text-amber-700 dark:text-amber-400",
                headTone === "off" && "bg-muted text-muted-foreground"
              )}
            >
              {problem ? <TriangleAlert /> : <MonitorSmartphone />}
            </span>
            <div className="min-w-0 flex-1">
              <div className="text-[13px] leading-[18px] font-semibold">
                {headline}
              </div>
              {subline ? (
                <div
                  className={cn(
                    "text-[11.5px] leading-4 text-muted-foreground",
                    !isOff && "truncate"
                  )}
                >
                  {subline}
                </div>
              ) : null}
            </div>
            {isOff ? null : (
              <Button
                variant="ghost"
                size="icon-sm"
                className="-mr-1 shrink-0 text-muted-foreground"
                aria-label={t("settings")}
                title={t("settings")}
                onClick={openSettings}
              >
                <Settings2 className="size-3.5" />
              </Button>
            )}
          </div>

          {note ? (
            <div className="px-3.5 pb-3">
              <div
                role="alert"
                className="flex items-start gap-2 rounded-lg bg-amber-500/10 px-2.5 py-2 text-xs leading-[18px] text-amber-700 dark:text-amber-400"
              >
                <TriangleAlert
                  className="mt-0.5 size-3.5 shrink-0"
                  aria-hidden="true"
                />
                <span className="min-w-0 flex-1">{note.text}</span>
                {note.fix}
              </div>
            </div>
          ) : null}

          {isOff ? null : (
            <DevicesInUse
              relay={relay}
              directOnline={summary.directOnline}
              directClients={summary.directOnline ? (directClients ?? 0) : 0}
            />
          )}

          <Section caption={t("methods")}>
            {srnRow}
            {ownRows}
            {directRow}
          </Section>

          <div className={cn("flex gap-2 border-t", BLOCK)}>
            {isOff ? (
              <>
                <Button
                  className="flex-1"
                  disabled={srnBusy || srnSwitchCtl.busy}
                  onClick={enableWithSrn}
                >
                  <SrnRingIcon className="size-4" />
                  {t("enableWithSrn")}
                </Button>
                <Button
                  variant="outline"
                  size="icon"
                  className="shrink-0"
                  aria-label={t("settings")}
                  title={t("settings")}
                  onClick={openSettings}
                >
                  <Settings2 className="size-3.5" />
                </Button>
              </>
            ) : (
              <Button
                className="flex-1"
                disabled={!canConnect}
                onClick={() => {
                  setOpen(false)
                  setConnectOpen(true)
                }}
              >
                <QrCode className="size-3.5" />
                {t("addDevice")}
              </Button>
            )}
          </div>
        </PopoverContent>
      </Popover>

      <ConnectDeviceDialog open={connectOpen} onOpenChange={setConnectOpen} />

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
              {t("confirmDescription", {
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
              {t("confirmStart")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {tokenConfirm.dialog}
      {srnSwitchCtl.tokenDialog}
    </>
  )
}
