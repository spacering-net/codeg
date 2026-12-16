/**
 * The Shell page: starts the service worker, pairs or resumes, owns the
 * tunnel, creates the App frame and keeps it connected.
 *
 * Start-up order matters for the App: the frame is created only after the
 * worker controls this page, this page owns the current generation and the
 * tunnel is ready, and the hello listener is installed before that, so the
 * App's first request and first hello always find everything in place.
 */
import { APP_FRAME_NAME, AppBridge } from "../app-bridge/bridge.ts"
import type { Translate } from "../i18n/index.ts"
import { normalizeOrigin } from "../proto/codec.ts"
import {
  isPairingFragment,
  isPairingLinkExpired,
  parsePairingFragment,
  type PairingLinkPayload,
} from "../proto/pairing.ts"
import { PAIR_APPROVAL_TIMEOUT_MS } from "../proto/wire.ts"
import {
  forgetHost,
  loadHost,
  updateHostName,
  type HostRecord,
} from "../store/devices.ts"
import {
  currentUserAgent,
  defaultDeviceName,
  loadDeviceName,
  normalizeDeviceName,
  saveDeviceName,
} from "../store/meta.ts"
import { SWITCHED_PATH } from "../sw/protocol.ts"
import {
  pair,
  resume,
  type Ctrl,
  type PairResult,
  type Tunnel,
} from "../tunnel/client.ts"
import type { Action, ShellView } from "../ui/view.ts"
import {
  backoffDelay,
  errorCode,
  isTransient,
  pairingErrorKind,
  resumeErrorKind,
  type ShellErrorKind,
} from "./errors.ts"
import { FetchServer } from "./fetch-server.ts"
import { takePairingFragment } from "./fragment.ts"
import {
  SwLink,
  setFlag,
  takeFlag,
  takeRateLimited,
  type ClaimResult,
} from "./sw-link.ts"

/** Set by the "switched" page's "open here": take over without asking. */
const TAKEOVER_FLAG = "codeg-relay:takeover"
/** After the Host said goodbye (restart, update), give it a moment. */
const BYE_RETRY_DELAY_MS = 1_500
/** When this tab last reloaded because the Host asked for a newer Shell. */
const SHELL_UPDATE_FLAG = "codeg-relay:shell-update"
/** At most one such reload per tab in this long: an update that changed
 *  nothing would otherwise reload, resume and be asked again forever. */
const SHELL_UPDATE_INTERVAL_MS = 10 * 60_000

type Phase =
  | "boot"
  | "landing"
  | "pairing"
  | "takeover"
  | "connecting"
  | "retrying"
  | "app"
  | "error"
  | "switched"

function nowSeconds(): number {
  return Math.floor(Date.now() / 1000)
}

function shellOrigin(): string {
  try {
    return normalizeOrigin(location.origin)
  } catch {
    return location.origin
  }
}

export interface ControllerEnv {
  /** Reloads the Shell page. */
  reload(): void
}

const browserEnv: ControllerEnv = {
  reload: () => location.reload(),
}

export class ShellController {
  private readonly view: ShellView
  private readonly t: Translate
  private readonly sw: SwLink
  private readonly bridge: AppBridge
  private readonly fetches: FetchServer
  private readonly env: ControllerEnv

  private phase: Phase = "boot"
  private record: HostRecord | null = null
  private tunnel: Tunnel | null = null
  private gen: number | null = null
  private frame: HTMLIFrameElement | null = null
  /** The App in `frame` sent its hello (§12): it handles reconnects itself. */
  private frameGreeted = false
  private buildId: string | null = null
  private hostVersion = ""
  private hostName = ""
  private attempt: AbortController | null = null
  private retryTimer: ReturnType<typeof setTimeout> | null = null
  private retryCount = 0
  private lastFailure: ShellErrorKind | null = null
  private byeReason: string | null = null

  constructor(view: ShellView, t: Translate, env: ControllerEnv = browserEnv) {
    this.view = view
    this.t = t
    this.env = env
    this.fetches = new FetchServer({
      tunnel: () => this.tunnel,
      gen: () => this.gen,
    })
    this.sw = new SwLink({
      onFetch: (message, port) => this.fetches.handle(message, port),
      onRevoked: (gen) => this.onRevoked(gen),
      onControllerChange: () => void this.onControllerChange(),
    })
    this.bridge = new AppBridge({
      origin: location.origin,
      frameWindow: () => this.frame?.contentWindow ?? null,
      tunnel: () => this.tunnel,
      hostInfo: () => ({
        hostVersion: this.hostVersion,
        hostName: this.hostName,
      }),
    })
  }

  async start(): Promise<void> {
    // First of all, before anything can fail or wait: the pairing secret
    // leaves the address bar.
    const fragment = takePairingFragment(location, history)
    // A pairing link opened in this tab while it runs only changes the
    // fragment: start again so it is consumed like one opened fresh.
    window.addEventListener("hashchange", () => {
      if (isPairingFragment(location.hash)) this.env.reload()
    })
    const forceTakeover = takeFlag(TAKEOVER_FLAG)
    if (location.pathname === SWITCHED_PATH) {
      this.showSwitched()
      return
    }
    if (!SwLink.supported() || !globalThis.crypto?.subtle) {
      this.showPairingError("unsupported")
      return
    }
    this.view.show({ kind: "starting" })
    let started: "ok" | "reloading" | "failed"
    try {
      started = await this.sw.start()
    } catch {
      started = "failed"
    }
    if (started === "reloading") return
    if (started === "failed") {
      this.showPairingError("unsupported")
      return
    }
    try {
      await this.sw.hello(null)
    } catch {
      this.showPairingError("unsupported")
      return
    }
    if (location.pathname !== "/") history.replaceState(null, "", "/")
    this.listen()

    this.record = await loadHost().catch(() => null)
    if (fragment !== null) {
      await this.beginPairing(fragment)
    } else if (this.record) {
      await this.acquire(this.record.hostId, forceTakeover)
    } else {
      this.showLanding()
    }
  }

  private listen(): void {
    window.addEventListener("message", (event) => {
      const hello = this.bridge.handleWindowMessage({
        source: event.source,
        origin: event.origin,
        data: event.data,
        ports: event.ports,
      })
      if (hello) this.frameGreeted = true
    })
    window.addEventListener("online", () => this.wake())
    window.addEventListener("pageshow", (event) => {
      if (event.persisted) this.wake()
    })
    window.addEventListener("pagehide", () => this.fetches.abortAll())
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "visible") this.wake()
    })
  }

  // -------------------------------------------------------------------------
  // Pairing

  private async beginPairing(fragment: string): Promise<void> {
    let payload: PairingLinkPayload
    try {
      payload = parsePairingFragment(fragment)
    } catch {
      this.showPairingError("bad_link")
      return
    }
    if (isPairingLinkExpired(payload, nowSeconds())) {
      this.showPairingError("expired")
      return
    }
    const ua = currentUserAgent()
    const deviceName = await loadDeviceName().catch(() => defaultDeviceName(ua))
    this.phase = "pairing"
    this.view.show({
      kind: "pair-form",
      hostName: payload.name || this.t("common.computer"),
      deviceName,
      onSubmit: (name) => void this.runPairing(payload, name),
      onCancel: () => this.showLanding(),
    })
  }

  private async runPairing(
    payload: PairingLinkPayload,
    rawName: string
  ): Promise<void> {
    if (isPairingLinkExpired(payload, nowSeconds())) {
      this.showPairingError("expired")
      return
    }
    const entered = normalizeDeviceName(rawName)
    const deviceName = entered || defaultDeviceName(currentUserAgent())
    void saveDeviceName(entered).catch(() => undefined)

    const attempt = this.newAttempt()
    const hostName = payload.name || this.t("common.computer")
    const cancel = () => attempt.abort()
    let sasShown = false
    this.view.show({ kind: "connecting", hostName, onCancel: cancel })

    let result: PairResult
    try {
      result = await pair(
        { shellOrigin: shellOrigin(), payload },
        {
          deviceName,
          signal: attempt.signal,
          onSas: (sas) => {
            if (!this.isCurrent(attempt)) return
            sasShown = true
            this.view.show({
              kind: "sas",
              hostName,
              sas,
              deadline: Date.now() + PAIR_APPROVAL_TIMEOUT_MS,
              onCancel: cancel,
            })
          },
        }
      )
    } catch (err) {
      if (!this.isCurrent(attempt)) return
      this.attempt = null
      if (attempt.signal.aborted) {
        this.showLanding()
        return
      }
      this.showPairingError(pairingErrorKind(errorCode(err), sasShown))
      return
    }
    if (!this.isCurrent(attempt)) {
      result.tunnel.close()
      return
    }
    this.attempt = null
    // `pair()` stored the record already.
    this.record = result.record
    this.adoptTunnel(result.tunnel)
    await this.acquire(result.record.hostId, false)
  }

  // -------------------------------------------------------------------------
  // Ownership and connection

  /**
   * Becomes the owner for `hostId` (asking first when another tab is using
   * Codeg), then connects, or opens the App right away with a tunnel that
   * pairing just produced.
   */
  private async acquire(hostId: string, force: boolean): Promise<void> {
    let claim: ClaimResult
    try {
      claim = await this.sw.claim(hostId, force)
    } catch {
      this.showResumeError("protocol", false)
      return
    }
    if (claim.kind === "busy") {
      this.phase = "takeover"
      this.view.show({
        kind: "takeover",
        onTakeover: () => void this.acquire(hostId, true),
      })
      return
    }
    this.gen = claim.gen
    if (this.tunnel) this.onTunnelReady()
    else void this.connect()
  }

  /** Whether `attempt` is still the one in progress. A method, not an
   *  inline comparison: TypeScript keeps narrowing `this.attempt` across
   *  awaits and calls that reassign it. */
  private isCurrent(attempt: AbortController): boolean {
    return this.attempt === attempt
  }

  private newAttempt(): AbortController {
    this.attempt?.abort()
    const attempt = new AbortController()
    this.attempt = attempt
    return attempt
  }

  private clearRetry(): void {
    if (this.retryTimer !== null) clearTimeout(this.retryTimer)
    this.retryTimer = null
  }

  private async connect(): Promise<void> {
    if (this.tunnel || this.attempt || this.gen === null || !this.record) {
      return
    }
    this.clearRetry()
    const attempt = this.newAttempt()
    if (this.frame) {
      this.view.setBanner({ text: this.bannerText(), actions: [] })
    } else if (this.lastFailure === null) {
      this.phase = "connecting"
      this.view.show({
        kind: "connecting",
        hostName: this.displayHostName(),
        onCancel: null,
      })
    }

    // The stored record is the fresh one: the tunnel keeps its relay list
    // current (`relays.update`).
    const known = this.record
    const stored = await loadHost().catch(() => known)
    if (!this.isCurrent(attempt)) return
    if (!stored || stored.hostId !== known.hostId) {
      // Forgotten (or replaced) in another tab.
      this.attempt = null
      this.teardown()
      this.record = stored
      this.showLanding()
      return
    }
    this.record = stored

    let tunnel: Tunnel
    try {
      tunnel = await resume(stored, { signal: attempt.signal })
    } catch (err) {
      if (!this.isCurrent(attempt)) return
      this.attempt = null
      if (attempt.signal.aborted) return
      const kind = resumeErrorKind(errorCode(err))
      if (isTransient(kind)) this.scheduleRetry(kind)
      else this.fail(kind)
      return
    }
    if (!this.isCurrent(attempt)) {
      tunnel.close()
      return
    }
    this.attempt = null
    this.retryCount = 0
    this.lastFailure = null
    this.adoptTunnel(tunnel)
    this.onTunnelReady()
  }

  private scheduleRetry(kind: ShellErrorKind): void {
    this.lastFailure = kind
    this.clearRetry()
    const delay = backoffDelay(this.retryCount)
    this.retryCount += 1
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null
      void this.connect()
    }, delay)
    this.phase = "retrying"
    if (this.frame) {
      this.view.setBanner({
        text: this.bannerText(),
        actions: [{ label: this.t("action.retry"), onClick: this.retryNow }],
      })
    } else {
      this.showResumeError(kind, true)
    }
  }

  /** Try again now (button, back online, page visible again). */
  private readonly retryNow = (): void => {
    this.retryCount = 0
    this.clearRetry()
    void this.connect()
  }

  private wake(): void {
    if (this.phase !== "retrying" || this.tunnel || this.attempt) return
    this.retryNow()
  }

  private bannerText(): string {
    switch (this.lastFailure) {
      case "host_offline":
        return this.t("banner.hostOffline")
      case "unreachable":
        return this.t("banner.unreachable")
      default:
        return this.t("banner.reconnecting")
    }
  }

  private adoptTunnel(tunnel: Tunnel): void {
    this.tunnel = tunnel
    tunnel.onclose = () => this.onTunnelClosed(tunnel)
    tunnel.oncontrol = (msg) => this.onControl(msg)
  }

  private onControl(msg: Ctrl): void {
    // `relays.update` is stored by the tunnel itself.
    if (msg.t === "bye") this.byeReason = msg.reason
  }

  private onTunnelReady(): void {
    const tunnel = this.tunnel
    const record = this.record
    if (!tunnel || !record || this.gen === null) return
    this.hostVersion = tunnel.hostVersion
    this.hostName = tunnel.hostName || record.hostName
    document.title = this.t("app.title", { host: this.hostName })
    this.sw.hostBuild(this.gen, tunnel.buildId)
    if (this.hostName !== record.hostName) this.renameStoredHost(record)
    // A new Host build means new App files: reload the App instead of
    // letting the old one talk to the new Host.
    const rebuilt = this.buildId !== null && this.buildId !== tunnel.buildId
    this.buildId = tunnel.buildId
    this.phase = "app"
    this.lastFailure = null
    this.view.setBanner(null)
    // A frame whose App never said hello did not start (its first page
    // failed with the tunnel, say) and would never reconnect by itself.
    if (!this.frame || rebuilt || !this.frameGreeted) this.openFrame()
    else this.view.showApp(this.frame)
  }

  private renameStoredHost(record: HostRecord): void {
    const hostName = this.hostName
    this.record = { ...record, hostName }
    // Best effort: only the name shown until the next connection.
    void updateHostName(record.hostId, record.tag, hostName).catch(
      () => undefined
    )
  }

  private openFrame(): void {
    this.bridge.reset()
    this.frame?.remove()
    const frame = document.createElement("iframe")
    // The name tells the App it runs inside a Shell (and which contract);
    // it must be set before the frame loads.
    frame.name = APP_FRAME_NAME
    frame.title = this.hostName
    frame.className = "app-frame"
    frame.setAttribute("allow", "clipboard-read; clipboard-write; fullscreen")
    frame.src = "/"
    this.frame = frame
    this.frameGreeted = false
    this.view.showApp(frame)
  }

  private onTunnelClosed(tunnel: Tunnel): void {
    if (this.tunnel !== tunnel) return
    this.tunnel = null
    this.bridge.tunnelLost()
    this.fetches.abortAll()
    const bye = this.byeReason
    this.byeReason = null
    // Only a running App reconnects on its own; elsewhere (waiting for a
    // takeover decision, say) the next step connects when it needs to.
    if (this.phase !== "app") return
    if (bye === "revoked") {
      this.fail("unknown_device")
      return
    }
    if (bye === "update_shell") {
      if (takeRateLimited(SHELL_UPDATE_FLAG, SHELL_UPDATE_INTERVAL_MS)) {
        void this.sw.update().finally(() => this.env.reload())
      } else {
        // Updated a moment ago and still not what the Host wants.
        this.fail("protocol")
      }
      return
    }
    this.lastFailure = null
    this.phase = "retrying"
    this.view.setBanner({ text: this.bannerText(), actions: [] })
    if (bye === null) {
      void this.connect()
    } else {
      this.retryTimer = setTimeout(() => {
        this.retryTimer = null
        void this.connect()
      }, BYE_RETRY_DELAY_MS)
    }
  }

  /** Drops the tunnel, the App frame and any attempt in progress. */
  private teardown(): void {
    this.attempt?.abort()
    this.attempt = null
    this.clearRetry()
    const tunnel = this.tunnel
    this.tunnel = null
    tunnel?.close()
    this.bridge.reset()
    this.fetches.abortAll()
    this.frame?.remove()
    this.frame = null
    this.frameGreeted = false
    this.buildId = null
    this.view.clearApp()
    this.view.setBanner(null)
  }

  private fail(kind: ShellErrorKind): void {
    this.teardown()
    this.showResumeError(kind, false)
  }

  /**
   * Forgets the pairing the screen was showing, taken when the button was
   * drawn: a retry behind it may since have read another tab's new pairing.
   */
  private async forget(
    shown: { hostId: string; tag: string } | null
  ): Promise<void> {
    this.teardown()
    // Only the pairing this tab showed: another tab may have paired again.
    if (shown) {
      await forgetHost(shown).catch(() => undefined)
    }
    this.record = await loadHost().catch(() => null)
    this.hostName = ""
    this.lastFailure = null
    this.showLanding()
  }

  /** Back to the stored computer from a landing or error screen. */
  private reconnectStored(): void {
    const record = this.record
    if (!record) {
      this.showLanding()
      return
    }
    this.teardown()
    this.retryCount = 0
    this.lastFailure = null
    void this.acquire(record.hostId, false)
  }

  private onRevoked(gen: number): void {
    if (this.gen !== gen) return
    this.teardown()
    this.gen = null
    this.showSwitched()
  }

  /** A new worker version took over: make sure this page still owns. */
  private async onControllerChange(): Promise<void> {
    const gen = this.gen
    if (gen === null) return
    try {
      const { owner } = await this.sw.hello(gen)
      if (!owner && this.gen === gen) this.onRevoked(gen)
    } catch {
      // The next request shows whether the worker still answers.
    }
  }

  // -------------------------------------------------------------------------
  // Screens

  private displayHostName(): string {
    return this.hostName || this.record?.hostName || this.t("common.computer")
  }

  private showLanding(): void {
    this.phase = "landing"
    this.view.show({
      kind: "landing",
      storedHostName: this.record ? this.record.hostName : null,
      onConnectStored: () => this.reconnectStored(),
    })
  }

  private showSwitched(): void {
    this.phase = "switched"
    this.view.show({
      kind: "switched",
      onOpenHere: () => {
        setFlag(TAKEOVER_FLAG)
        location.replace("/")
      },
    })
  }

  /** Failures of pairing (and of starting at all): scan again. */
  private showPairingError(kind: ShellErrorKind): void {
    this.phase = "error"
    const actions: Action[] = []
    if (kind === "unsupported") {
      actions.push({
        label: this.t("action.reload"),
        onClick: () => this.env.reload(),
      })
    } else {
      actions.push({
        label: this.t("action.rescan"),
        onClick: () => this.showLanding(),
        kind: "primary",
      })
      const stored = this.record
      if (stored) {
        actions.push({
          label: this.t("action.connectTo", { host: stored.hostName }),
          onClick: () => this.reconnectStored(),
        })
      }
    }
    this.view.show({
      kind: "error",
      error: kind,
      hostName: this.displayHostName(),
      retrying: false,
      actions,
    })
  }

  /** Failures of connecting to the stored computer. */
  private showResumeError(kind: ShellErrorKind, retrying: boolean): void {
    if (!retrying) this.phase = "error"
    const actions: Action[] = []
    const shown = this.record
      ? { hostId: this.record.hostId, tag: this.record.tag }
      : null
    const forget: Action = {
      label: this.t("action.forget"),
      onClick: () => void this.forget(shown),
      kind: "ghost",
    }
    if (kind === "unknown_device") {
      actions.push(
        {
          label: this.t("action.rescan"),
          onClick: () => this.showLanding(),
          kind: "primary",
        },
        {
          label: this.t("action.retry"),
          onClick: () => this.reconnectStored(),
        }
      )
    } else if (retrying) {
      actions.push({
        label: this.t("action.retry"),
        onClick: this.retryNow,
        kind: "primary",
      })
    } else {
      actions.push({
        label: this.t("action.retry"),
        onClick: () => this.reconnectStored(),
        kind: "primary",
      })
    }
    if (this.record) actions.push(forget)
    this.view.show({
      kind: "error",
      error: kind,
      hostName: this.displayHostName(),
      retrying,
      actions,
    })
  }
}
