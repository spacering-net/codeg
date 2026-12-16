"use client"

/**
 * Remote access, bottom-right of the workspace: whether other devices can
 * reach this Codeg right now, by direct access (the web service) or through
 * a relay, and how many are using it. A passive signal first — the glyph is
 * green while either method is up, yellow while one is switched on but
 * needs attention (its port taken, SpaceRing wanting a sign-in, a relay
 * refusing its key, no relay reachable), and the number beside it counts
 * the devices in remote use. The popover switches each method, lists the
 * devices, and opens "Connect a device" and Settings.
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

import { useEffect, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  AppWindow,
  Check,
  Copy,
  Laptop,
  Plus,
  RadioTower,
  Settings2,
  Smartphone,
  Wifi,
} from "lucide-react"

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
import { openRemoteAccessSettings } from "@/components/remote-access/helpers"
import {
  isLoopbackAddress,
  linkTone,
  preferredAddress,
  summarizeRemoteAccess,
  type DirectAccessState,
  type LinkTone,
  type RemoteAccessTone,
} from "@/components/remote-access/summary"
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
import { toErrorMessage } from "@/lib/app-error"
import { setRelayEnabled } from "@/lib/remote-access/api"
import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"
import {
  hasRemoteAccessUi,
  useDirectAccessClients,
  useRelayDevices,
  useRelayStatus,
} from "@/lib/remote-access/use-remote-access"
import { isDesktop } from "@/lib/transport"
import { asWebServiceHost, isLoopbackHost } from "@/lib/web-service/hosts"
import {
  useWebServerStartErrorMessage,
  webServerErrorCode,
} from "@/lib/web-service/start-error"
import { useLocalWebServerStatus } from "@/lib/web-service/use-local-web-server-status"
import { copyTextToClipboard, cn } from "@/lib/utils"

const DEFAULT_PORT = 3080

const TONE_CLASS: Record<RemoteAccessTone, string> = {
  online: "text-emerald-600 dark:text-emerald-400",
  warning: "text-amber-500 dark:text-amber-400",
  idle: "hover:text-foreground",
}

const DOT_CLASS: Record<LinkTone, string> = {
  ok: "bg-emerald-500",
  busy: "bg-sky-500",
  warn: "bg-amber-500",
  error: "bg-red-500",
  off: "bg-muted-foreground/50",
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

function Dot({ tone }: { tone: LinkTone }) {
  return (
    <span
      aria-hidden="true"
      data-tone={tone}
      className={cn("size-1.5 shrink-0 rounded-full", DOT_CLASS[tone])}
    />
  )
}

function CopyAddress({ address }: { address: string }) {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const [copied, markCopied] = useCopiedFlag()
  return (
    <button
      type="button"
      onClick={async () => {
        if (await copyTextToClipboard(address)) markCopied()
      }}
      aria-label={t("copyAddress")}
      title={t("copyAddress")}
      className="text-muted-foreground transition-colors hover:text-foreground"
    >
      {copied ? (
        <Check className="size-3 text-green-500" />
      ) : (
        <Copy className="size-3" />
      )}
    </button>
  )
}

function MethodRow({
  icon,
  title,
  children,
  action,
}: {
  icon: ReactNode
  title: string
  children: ReactNode
  action?: ReactNode
}) {
  return (
    <div className="flex items-center gap-2.5 rounded-lg px-1 py-1.5">
      <span className="text-muted-foreground [&_svg]:size-3.5">{icon}</span>
      <div className="min-w-0 flex-1">
        <div className="text-xs font-medium">{title}</div>
        <div className="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5 text-2xs text-muted-foreground">
          {children}
        </div>
      </div>
      {action}
    </div>
  )
}

/** "SpaceRing" for the hosted relay, the saved name for a self-hosted one. */
function useLinkLabel() {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const tr = useTranslations("RemoteAccess")
  return (link: RelayLinkStatus, status: RelayStatus) => {
    if (link.kind !== "srn") return link.name
    const name = tr("spaceRing")
    if (!link.enabled) return name
    if (!status.srn.signedIn) return t("srnSignIn", { name })
    if (status.srn.needsScope) return t("srnScope", { name })
    return name
  }
}

function DeviceIcon({ userAgent }: { userAgent: string }) {
  const className = "size-3.5 shrink-0 text-muted-foreground"
  return /iphone|ipad|ipod|android|mobile/i.test(userAgent) ? (
    <Smartphone className={className} />
  ) : (
    <Laptop className={className} />
  )
}

/** Devices in remote use right now. Mounted only while the popover is open,
 *  so the device list is read only when someone looks. */
function DevicesInUse({
  relay,
  directClients,
}: {
  relay: RelayStatus | null | undefined
  directClients: number
}) {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const tr = useTranslations("RemoteAccess")
  const { devices } = useRelayDevices()
  const online = relay?.enabled ? (devices ?? []).filter((d) => d.online) : []
  const relayName = (id: string | null) => {
    const link = relay?.links.find((l) => l.id === id)
    if (!link) return null
    return link.kind === "srn" ? tr("spaceRing") : link.name
  }

  if (online.length === 0 && directClients === 0) {
    return (
      <p className="px-1 text-2xs text-muted-foreground">{t("noDevices")}</p>
    )
  }
  return (
    <ul className="grid gap-0.5">
      {online.map((device) => {
        const via = relayName(device.viaRelayId)
        return (
          <li
            key={device.id}
            className="flex items-center gap-2 px-1 py-0.5 text-xs"
          >
            <DeviceIcon userAgent={device.userAgent} />
            <span className="min-w-0 flex-1 truncate">{device.name}</span>
            {via && (
              <span className="shrink-0 text-2xs text-muted-foreground">
                {t("viaRelay", { relay: via })}
              </span>
            )}
          </li>
        )
      })}
      {directClients > 0 && (
        <li className="flex items-center gap-2 px-1 py-0.5 text-xs">
          <AppWindow className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="min-w-0 flex-1 truncate">
            {t("browsers", { count: directClients })}
          </span>
          <span className="shrink-0 text-2xs text-muted-foreground">
            {t("direct")}
          </span>
        </li>
      )}
    </ul>
  )
}

export function StatusBarRemoteAccess() {
  const t = useTranslations("Folder.statusBar.remoteAccess")
  const startErrorMessage = useWebServerStartErrorMessage()
  const [visible] = useState(hasRemoteAccessUi)
  // A browser here is on codeg-server's direct access: it is always on, and
  // not this window's to stop.
  const [server] = useState(() => !isDesktop())
  const { status, refresh, mark, applySince } = useLocalWebServerStatus()
  const { status: relay, refresh: refreshRelay } = useRelayStatus()
  const directClients = useDirectAccessClients()
  const linkLabel = useLinkLabel()

  const [open, setOpen] = useState(false)
  const [connectOpen, setConnectOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [relayBusy, setRelayBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [failure, setFailure] = useState<StartFailure | null>(null)
  /** Auto-start is on but its port is taken by something else. */
  const [blockedPort, setBlockedPort] = useState<number | null>(null)
  /** The network-wide start awaiting confirmation. */
  const [pending, setPending] = useState<StartTarget | null>(null)

  // Stopped while meant to start with Codeg: say so if the port is why.
  // Re-checked each time direct access stops; a stop also settles what an
  // earlier failed start from here said.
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
      setFailure(null)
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

  if (!visible) return null
  // The desktop waits for its first answer, so the glyph never flashes
  // grey before turning green.
  if (!server && status === undefined) return null

  const direct = directState(server, status, failure, blockedPort)
  const summary = summarizeRemoteAccess({ direct, relay, directClients })
  const running = status ?? null

  const handleOpenChange = (next: boolean) => {
    setOpen(next)
    if (!next) return
    setError(null)
    void refresh()
    void refreshRelay()
  }

  const start = async (target: StartTarget) => {
    setBusy(true)
    setError(null)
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
      setError(startErrorMessage(e, target.port))
    } finally {
      setBusy(false)
    }
  }

  const stop = async () => {
    setBusy(true)
    setError(null)
    const since = mark()
    try {
      await stopWebServer()
      applySince(null, since)
      setFailure(null)
    } catch {
      setError(t("stopFailed"))
    } finally {
      setBusy(false)
    }
  }

  const handleStart = async () => {
    setBusy(true)
    setError(null)
    // Fresh, not what was read before: Settings may have switched the host
    // since, and a network-wide start must never slip through without its
    // confirmation.
    let saved: WebServiceConfig
    try {
      saved = await getWebServiceConfig()
    } catch (e) {
      setError(startErrorMessage(e, DEFAULT_PORT))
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

  const toggleRelay = async (enabled: boolean) => {
    setRelayBusy(true)
    setError(null)
    try {
      await setRelayEnabled(enabled)
    } catch (e) {
      setError(t("relayToggleFailed", { message: toErrorMessage(e) }))
    } finally {
      setRelayBusy(false)
      void refreshRelay()
    }
  }

  // Tooltip: both methods and the device count, in a line.
  const tooltipParts: string[] = []
  if (summary.tone === "idle" && !summary.relayOn) {
    tooltipParts.push(t("tooltipOff"))
  } else {
    tooltipParts.push(
      summary.directOnline ? t("tooltipDirectOn") : t("tooltipDirectOff")
    )
    if (!summary.relayOn) tooltipParts.push(t("tooltipRelayOff"))
    else if (summary.relayOnline) tooltipParts.push(t("tooltipRelayOnline"))
    else tooltipParts.push(t("tooltipRelayDown"))
    if (summary.devices > 0) {
      tooltipParts.push(t("tooltipDevices", { count: summary.devices }))
    }
    if (summary.tone === "warning") tooltipParts.push(t("tooltipProblem"))
  }
  const tooltip = [t("title"), ...tooltipParts].join(" · ")

  const badge = {
    online: t("badgeOnline"),
    warning: t("badgeWarning"),
    idle: t("badgeIdle"),
  }[summary.tone]

  // Direct access row.
  let directMeta: ReactNode
  if (direct.kind === "server") {
    directMeta = (
      <>
        <Dot tone="ok" />
        {t("directServer")}
      </>
    )
  } else if (direct.kind === "running" && running) {
    const address =
      preferredAddress(running.addresses) ??
      `${running.bindHost}:${running.port}`
    directMeta = (
      <>
        <Dot tone="ok" />
        <code className="min-w-0 truncate select-all">{address}</code>
        {isLoopbackAddress(running.bindHost) && <span>{t("localOnly")}</span>}
        <CopyAddress address={address} />
      </>
    )
  } else if (direct.kind === "problem") {
    directMeta = (
      <>
        <Dot tone="error" />
        {direct.reason === "port_in_use"
          ? t("portInUse", { port: direct.port })
          : t("startFailed")}
      </>
    )
  } else {
    directMeta = (
      <>
        <Dot tone="off" />
        {t("off")}
      </>
    )
  }

  // Relay row: each switched-on relay with its state.
  let relayMeta: ReactNode
  const enabledLinks = relay?.enabled
    ? relay.links.filter((l) => l.enabled)
    : []
  if (!relay?.enabled) {
    relayMeta = (
      <>
        <Dot tone="off" />
        {t("off")}
      </>
    )
  } else if (enabledLinks.length === 0) {
    relayMeta = (
      <>
        <Dot tone="warn" />
        {t("noRelay")}
      </>
    )
  } else {
    relayMeta = enabledLinks.map((link, i) => (
      <span key={link.id} className="inline-flex items-center gap-1">
        {i > 0 && <span aria-hidden="true">·</span>}
        <Dot tone={linkTone(link, relay)} />
        {linkLabel(link, relay)}
      </span>
    ))
  }

  let directSwitch: ReactNode = null
  if (!server) {
    directSwitch = (
      <Switch
        aria-label={t("direct")}
        checked={running !== null}
        disabled={busy}
        onCheckedChange={(next) => void (next ? handleStart() : stop())}
      />
    )
  }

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
              "flex items-center gap-1 transition-colors",
              TONE_CLASS[summary.tone]
            )}
          >
            <RadioTower className="size-3.5" />
            {summary.devices > 0 && (
              <span
                data-testid="remote-access-device-count"
                className="text-2xs tabular-nums"
              >
                {summary.devices}
              </span>
            )}
          </button>
        </PopoverTrigger>
        <PopoverContent side="top" align="end" className="w-80 gap-2 p-2.5">
          <div className="flex items-center justify-between gap-2">
            <span className="truncate text-xs font-medium">{t("title")}</span>
            <span
              className={cn(
                "flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-3xs font-medium",
                summary.tone === "online" &&
                  "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
                summary.tone === "warning" &&
                  "bg-amber-500/10 text-amber-600 dark:text-amber-400",
                summary.tone === "idle" && "bg-muted text-muted-foreground"
              )}
            >
              {badge}
            </span>
          </div>

          <div className="grid gap-0.5">
            <MethodRow
              icon={<Wifi />}
              title={t("direct")}
              action={directSwitch}
            >
              {directMeta}
            </MethodRow>
            <MethodRow
              icon={<RadioTower />}
              title={t("relay")}
              action={
                <Switch
                  aria-label={t("relay")}
                  checked={relay?.enabled === true}
                  disabled={relayBusy || !relay}
                  onCheckedChange={(next) => void toggleRelay(next)}
                />
              }
            >
              {relayMeta}
            </MethodRow>
          </div>

          {error && (
            <div
              role="alert"
              className="rounded-md border border-red-500/30 bg-red-500/5 px-2 py-1.5 text-2xs break-words text-red-400"
            >
              {error}
            </div>
          )}

          <div className="border-t pt-2">
            <div className="mb-1 px-1 text-2xs font-medium text-muted-foreground">
              {t("inUse")}
            </div>
            <DevicesInUse
              relay={relay}
              directClients={summary.directOnline ? (directClients ?? 0) : 0}
            />
          </div>

          <div className="flex gap-2 pt-1">
            <Button
              size="sm"
              className="flex-1"
              disabled={!canConnect}
              onClick={() => {
                setOpen(false)
                setConnectOpen(true)
              }}
            >
              <Plus className="h-3.5 w-3.5" />
              {t("connect")}
            </Button>
            <Button
              size="sm"
              variant="outline"
              className="flex-1"
              onClick={() => {
                setOpen(false)
                openRemoteAccessSettings()
              }}
            >
              <Settings2 className="h-3.5 w-3.5" />
              {t("settings")}
            </Button>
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
    </>
  )
}
