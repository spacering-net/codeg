/**
 * The Shell page: starts the service worker, pairs or resumes, owns the
 * tunnel, creates the App frame and keeps it connected.
 *
 * Start-up order matters for the App: the frame is created only after the
 * worker controls this page, this page owns the current generation and the
 * tunnel is ready, and the hello listener is installed before that, so the
 * App's first request and first hello always find everything in place.
 */
import {
  APP_FRAME_NAME,
  AppBridge,
  announceTunnelReady,
} from "../app-bridge/bridge.ts"
import {
  activeLocale,
  setActiveLocale,
  supportedLocale,
  type Locale,
  type Translate,
} from "../i18n/index.ts"
import { normalizeOrigin } from "../proto/codec.ts"
import {
  isPairingFragment,
  isPairingLinkExpired,
  parsePairingFragment,
  type PairingLinkPayload,
} from "../proto/pairing.ts"
import { PAIR_APPROVAL_TIMEOUT_MS } from "../proto/wire.ts"
import { isStoragePersistent } from "../store/db.ts"
import {
  forgetDeviceKey,
  forgetHost,
  loadHost,
  loadHosts,
  selectHost,
  updateHostName,
  type HostRecord,
  type PairingRef,
} from "../store/devices.ts"
import {
  currentUserAgent,
  defaultDeviceName,
  loadDeviceName,
  normalizeDeviceName,
  saveDeviceName,
} from "../store/meta.ts"
import { ensurePersisted } from "../store/persist.ts"
import {
  PUSH_RESYNC_CHANNEL,
  clearPushResync,
  pushResyncMark,
} from "../store/push-resync.ts"
import { SWITCHED_PATH } from "../sw/protocol.ts"
import {
  pair,
  probe,
  resume,
  setPageVisible,
  type Ctrl,
  type PairResult,
  type Tunnel,
} from "../tunnel/client.ts"
import type { Action, Banner, InstallOffer, ShellView } from "../ui/view.ts"
import {
  backoffDelay,
  errorCode,
  isTransient,
  pairingErrorKind,
  resumeErrorKind,
  retryCap,
  type ShellErrorKind,
} from "./errors.ts"
import { FetchServer } from "./fetch-server.ts"
import { takeOpenFragment, takePairingFragment } from "./fragment.ts"
import {
  applyHostName,
  copyText,
  cryptoSupported,
  currentPlatform,
  offersInstall,
} from "./install.ts"
import {
  pageAcceptsHost,
  pageHostId,
  pastedPairingFragment,
} from "./pairing-link.ts"
import {
  browserPushManager,
  pushResyncDelay,
  resyncPush,
  tunnelCall,
} from "./push-resync.ts"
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
/**
 * After the App frame's page loaded, how long the "opening" screen waits for
 * the App's hello before it shows the frame anyway: a page that is not the
 * App (an error answer, say) never says hello.
 */
const FRAME_LOAD_GRACE_MS = 3_000
/** Offline this long without a break (while visible): say why it may be. */
export const HOST_OFFLINE_HINT_MS = 10 * 60_000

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
  /** The page's host name: its first label may name the computer. */
  hostname(): string
  /** WebCrypto has X25519 and Ed25519. */
  cryptoSupported(): Promise<boolean>
  /** Offer "add to Home Screen" under the pairing form (iOS Safari). */
  offersInstall(): boolean
  /** Copies text; false when the browser refused. */
  copyText(text: string): Promise<boolean>
  /** The clock, in milliseconds. */
  now(): number
  /** False when pairings only last as long as the page (no IndexedDB). */
  storagePersistent(): Promise<boolean>
  /** Calls `onChange` whenever the worker saw the push subscription change. */
  listenPushResync(onChange: () => void): void
  /** The language the Shell is shown in. */
  locale(): Locale
  /** Shows the Shell in `locale` from now on, and next time. */
  setLocale(locale: Locale): void
}

function listenPushResync(onChange: () => void): void {
  if (typeof BroadcastChannel === "undefined") return
  const channel = new BroadcastChannel(PUSH_RESYNC_CHANNEL)
  channel.onmessage = () => onChange()
}

const browserEnv: ControllerEnv = {
  reload: () => location.reload(),
  hostname: () => location.hostname,
  cryptoSupported: () => cryptoSupported(),
  offersInstall: () => offersInstall(currentPlatform()),
  copyText,
  now: () => Date.now(),
  storagePersistent: () => isStoragePersistent(),
  listenPushResync,
  locale: () => activeLocale(),
  setLocale: (locale) => setActiveLocale(locale, true),
}

function pageVisible(): boolean {
  return document.visibilityState === "visible"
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
  private hosts: HostRecord[] = []
  private tunnel: Tunnel | null = null
  private gen: number | null = null
  private frame: HTMLIFrameElement | null = null
  /** The App in `frame` sent its hello (§12): it handles reconnects itself. */
  private frameGreeted = false
  /** The "opening" screen still covers `frame` (its App has not started). */
  private frameCovered = false
  /** App response bytes received since `frame` was created. */
  private frameBytes = 0
  private buildId: string | null = null
  private hostVersion = ""
  private hostName = ""
  private attempt: AbortController | null = null
  private retryTimer: ReturnType<typeof setTimeout> | null = null
  private retryCount = 0
  private lastFailure: ShellErrorKind | null = null
  private byeReason: string | null = null
  /** Since when every resume found the computer offline, while visible. */
  private offlineSince: number | null = null
  /** That has lasted `HOST_OFFLINE_HINT_MS`: the hint is shown. */
  private offlineHint = false
  /** The pairing is kept in memory only: a reload loses it. */
  private storageVolatile = false
  /** A push subscription report is under way (`push-resync.ts`). */
  private pushResyncing = false
  /** The last report could not reach the computer: it is tried again. */
  private pushResyncDue = false
  /** Reports in a row that could not reach the computer. */
  private pushResyncFailures = 0
  private pushResyncTimer: ReturnType<typeof setTimeout> | null = null

  constructor(view: ShellView, t: Translate, env: Partial<ControllerEnv> = {}) {
    this.view = view
    this.t = t
    this.env = { ...browserEnv, ...env }
    this.fetches = new FetchServer({
      tunnel: () => this.tunnel,
      gen: () => this.gen,
      onBytes: (count) => this.onFrameBytes(count),
    })
    this.sw = new SwLink({
      onFetch: (message, port) => this.fetches.handle(message, port),
      onRevoked: (gen) => this.onRevoked(gen),
      onControllerChange: () => void this.onControllerChange(),
      onOpenConversation: (hostId, conversationId) =>
        this.bridge.requestOpenConversation(hostId, conversationId),
    })
    this.bridge = new AppBridge({
      origin: location.origin,
      frameWindow: () => this.frame?.contentWindow ?? null,
      tunnel: () => this.tunnel,
      hostInfo: () => ({
        hostVersion: this.hostVersion,
        hostName: this.hostName,
      }),
      // Only the computer this page is connected to: an open request for
      // another one (the stored pairing changed meanwhile) is dropped.
      hostId: () => this.connectedHostId(),
      onLocale: (tag) => this.useLocale(tag),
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
    // Before anything is registered or stored: an old browser would fail
    // halfway through pairing with nothing the user can act on.
    if (!(await this.env.cryptoSupported())) {
      this.showPairingError("outdated")
      return
    }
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
    document.addEventListener("visibilitychange", () => {
      // A report waiting to be retried waits while nobody looks.
      if (pageVisible()) this.schedulePushResync()
      else this.clearPushResyncTimer()
    })

    // Said before pairing, while the user can still choose another browser.
    const persistent = await this.env.storagePersistent().catch(() => true)
    this.storageVolatile = !persistent
    this.hosts = await loadHosts().catch(() => [])
    this.record = (await loadHost().catch(() => null)) ?? this.hosts[0] ?? null
    applyHostName(this.record?.hostName ?? null)
    if (fragment !== null) {
      await this.beginPairing(fragment)
    } else if (
      this.selfHosted() &&
      this.hosts.length > 1 &&
      !location.hash.startsWith("#open=")
    ) {
      this.showChooser(forceTakeover)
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
      if (hello) {
        this.frameGreeted = true
        this.revealFrame()
      }
    })
    // A live tunnel checks itself (a probe PING) when the page comes back,
    // the network returns or the page is restored from the back/forward
    // cache; a retry waiting for its timer runs at once instead.
    setPageVisible(pageVisible())
    window.addEventListener("online", () => {
      probe()
      this.wake()
    })
    window.addEventListener("pageshow", (event) => {
      if (!event.persisted) return
      probe()
      this.wake()
    })
    window.addEventListener("pagehide", () => {
      this.fetches.abortAll()
      // Long App calls over the port: reset in the tunnel, not left running.
      this.bridge.abortRequests()
    })
    this.env.listenPushResync(() => this.resyncPush())
    document.addEventListener("visibilitychange", () => {
      const visible = pageVisible()
      setPageVisible(visible)
      if (visible) {
        this.wake()
      } else {
        // Only offline time the user watched counts towards the hint.
        this.offlineSince = null
      }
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
    // A computer's own page address takes that computer's links only, and
    // this is decided before any relay is contacted.
    if (!pageAcceptsHost(this.env.hostname(), payload.hostId)) {
      this.showPairingError("wrong_host")
      return
    }
    if (isPairingLinkExpired(payload, nowSeconds())) {
      this.showPairingError("expired")
      return
    }
    // One computer per address (a self-hosted relay's): replacing the one
    // stored here is the user's call. Read again: another tab may have
    // paired since this one looked.
    const stored = await loadHost().catch(() => this.record)
    this.hosts = await loadHosts().catch(() => this.hosts)
    this.record = stored
    if (stored && stored.hostId !== payload.hostId) {
      const alreadyListed = this.hosts.some((h) => h.hostId === payload.hostId)
      if (alreadyListed && this.selfHosted()) {
        await this.showPairForm(fragment, payload, null, true)
        return
      }
      this.phase = "pairing"
      const replaces = { hostId: stored.hostId, tag: stored.tag }
      this.view.show({
        kind: "replace",
        storedHostName: stored.hostName,
        onKeepBoth: this.selfHosted()
          ? () => void this.showPairForm(fragment, payload, null, true)
          : undefined,
        onContinue: () => void this.showPairForm(fragment, payload, replaces),
        onCancel: () => this.showLanding(),
      })
      return
    }
    await this.showPairForm(fragment, payload, null, this.hosts.length > 1)
  }

  /** `replaces`: the other computer's pairing the user agreed to replace. */
  private async showPairForm(
    fragment: string,
    payload: PairingLinkPayload,
    replaces: PairingRef | null,
    keepExisting = false
  ): Promise<void> {
    const ua = currentUserAgent()
    const deviceName = await loadDeviceName().catch(() => defaultDeviceName(ua))
    // Pasted into a Home Screen app, the link brings the language along.
    const link = `${shellOrigin()}/?hl=${this.env.locale()}${fragment}`
    this.phase = "pairing"
    // A Home Screen icon added from this screen gets the computer's name.
    applyHostName(payload.name || null)
    this.view.show({
      kind: "pair-form",
      hostName: payload.name || this.t("common.computer"),
      deviceName,
      storageVolatile: this.storageVolatile,
      install: this.installOffer(link),
      onSubmit: (name) =>
        void this.runPairing(payload, name, replaces, keepExisting),
      onCancel: () => this.showLanding(),
    })
  }

  private installOffer(link: string): InstallOffer | null {
    if (!this.env.offersInstall()) return null
    return { onCopy: () => this.env.copyText(link) }
  }

  /** A link pasted on the landing screen; returns why it was refused. */
  private onPaste(text: string): string | null {
    const pasted = pastedPairingFragment(text, shellOrigin())
    if (!pasted.ok) {
      const origin = pasted.reason === "origin"
      return this.t(origin ? "paste.wrongOrigin" : "paste.badLink")
    }
    if (pasted.locale) this.env.setLocale(pasted.locale)
    this.teardown()
    void this.beginPairing(pasted.fragment)
    return null
  }

  private async runPairing(
    payload: PairingLinkPayload,
    rawName: string,
    replaces: PairingRef | null,
    keepExisting = false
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
          replaces,
          keepExisting,
          confirmReplace: (stored) =>
            this.confirmReplace(stored, attempt, hostName),
          // This browser's push subscription was made for the replaced
          // computer, which would keep sending to it. Right when the new
          // pairing is stored: it stays even if `ready` never comes.
          onReplaced: () => this.endPushSubscription(),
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
    this.hosts = await loadHosts().catch(() => [result.record])
    // The tunnel can close while a replacement is being confirmed (a
    // queued `ready` still lets `pair()` succeed): resume instead.
    if (!result.tunnel.isClosed) this.adoptTunnel(result.tunnel)
    await this.acquire(result.record.hostId, false)
  }

  /**
   * Another tab stored `stored` (another computer) while this pairing was
   * approved: the user decides again. Cancelling ends the attempt.
   */
  private confirmReplace(
    stored: HostRecord,
    attempt: AbortController,
    hostName: string
  ): Promise<boolean> {
    return new Promise((resolve) => {
      if (!this.isCurrent(attempt)) {
        resolve(false)
        return
      }
      // What a cancel goes back to.
      this.record = stored
      attempt.signal.addEventListener("abort", () => resolve(false), {
        once: true,
      })
      const cancel = () => attempt.abort()
      this.view.show({
        kind: "replace",
        storedHostName: stored.hostName,
        onContinue: () => {
          if (!this.isCurrent(attempt)) return
          this.view.show({ kind: "connecting", hostName, onCancel: cancel })
          resolve(true)
        },
        onCancel: cancel,
      })
    })
  }

  private endPushSubscription(): void {
    void this.sw.unsubscribePush().catch(() => undefined)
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

  private connectedHostId(): string | null {
    return this.tunnel && this.record ? this.record.hostId : null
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
      this.view.setBanner(this.retryBanner(false))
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
      // The page origin lets a SpaceRing page look the computer up in the
      // relay directory when none of the stored relays has it.
      tunnel = await resume(stored, {
        signal: attempt.signal,
        pageOrigin: location.origin,
      })
    } catch (err) {
      if (!this.isCurrent(attempt)) return
      this.attempt = null
      if (attempt.signal.aborted) return
      const kind = resumeErrorKind(errorCode(err))
      this.noteOutcome(kind)
      if (isTransient(kind)) this.scheduleRetry(kind, retryCap(err))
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

  /**
   * Tracks how long every resume has found the computer offline while the
   * user watched. After `HOST_OFFLINE_HINT_MS` the computer may well have
   * reset its identity (a new host id, so the relays keep answering
   * "offline" to this pairing forever): the hint says so.
   */
  private noteOutcome(kind: ShellErrorKind | null): void {
    if (kind !== "host_offline" || !pageVisible()) {
      this.offlineSince = null
      this.offlineHint = false
      return
    }
    const now = this.env.now()
    if (this.offlineSince === null) this.offlineSince = now
    this.offlineHint = now - this.offlineSince >= HOST_OFFLINE_HINT_MS
  }

  /** A self-hosted relay's page (no host id in the address). */
  private selfHosted(): boolean {
    return pageHostId(this.env.hostname()) === null
  }

  /**
   * "Paste a pairing link" next to the offline hint. Only on a self-hosted
   * relay: a computer that reset its identity has a new host id and so a
   * new page address on SpaceRing, whose link this page does not take.
   */
  private pasteAction(): Action | null {
    if (!this.offlineHint || !this.selfHosted()) return null
    return {
      label: this.t("action.pasteLink"),
      onClick: () => {
        this.teardown()
        this.showLanding()
      },
    }
  }

  /** The banner over the App while it is not connected. */
  private retryBanner(withRetry: boolean): Banner {
    const actions: Action[] = []
    if (withRetry) {
      actions.push({ label: this.t("action.retry"), onClick: this.retryNow })
    }
    const paste = this.pasteAction()
    if (paste) actions.push(paste)
    const note = this.offlineHint ? this.t("hint.hostLongOffline") : null
    return { text: this.bannerText(), actions, note }
  }

  /**
   * `capMs`: the failure asks for a shorter delay (see `retryCap`). A hidden
   * page waits for `wake()` instead: background tabs retrying forever keep
   * the relay busy and, on a small plan, take the connections the visible
   * one needs.
   */
  private scheduleRetry(kind: ShellErrorKind, capMs: number | null): void {
    this.lastFailure = kind
    this.clearRetry()
    if (pageVisible()) {
      const backoff = backoffDelay(this.retryCount, Math.random, kind)
      const delay = Math.min(backoff, capMs ?? Infinity)
      this.retryCount += 1
      this.retryTimer = setTimeout(() => {
        this.retryTimer = null
        // Hidden meanwhile: `wake()` retries once the page is back.
        if (pageVisible()) void this.connect()
      }, delay)
    }
    this.phase = "retrying"
    if (this.frame) {
      this.view.setBanner(this.retryBanner(true))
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

  /** Retries at once if the page is waiting to (see `scheduleRetry`). */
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
      case "over_limit":
        return this.t("banner.overLimit")
      case "rate_limited":
        return this.t("banner.rateLimited")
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
    applyHostName(this.hostName)
    // Paired or resumed: the device key is worth keeping.
    void ensurePersisted()
    this.sw.hostBuild(this.gen, tunnel.buildId)
    if (this.hostName !== record.hostName) this.renameStoredHost(record)
    // A new Host build means new App files: reload the App instead of
    // letting the old one talk to the new Host.
    const rebuilt = this.buildId !== null && this.buildId !== tunnel.buildId
    this.buildId = tunnel.buildId
    this.phase = "app"
    this.lastFailure = null
    this.noteOutcome(null)
    this.view.setBanner(null)
    // A frame whose App never said hello did not start (its first page
    // failed with the tunnel, say) and would never reconnect by itself.
    if (!this.frame || rebuilt || !this.frameGreeted) this.openFrame()
    else this.view.showApp(this.frame)
    // A notification clicked with no Shell open started this page with
    // `#open=`; the bridge holds it until the App says hello. After the
    // frame exists: a new frame resets the bridge.
    const open = takeOpenFragment(location, history)
    if (open) {
      this.bridge.requestOpenConversation(open.hostId, open.conversationId)
    }
    // A notification tapped while reconnecting waited for this.
    this.bridge.tunnelReady()
    // The App reconnects its own connections now instead of at its next
    // backoff step.
    announceTunnelReady()
    this.resyncPush()
  }

  /**
   * Tells the computer about a push subscription the browser replaced, if
   * the worker saw that happen (`push-resync.ts`). Runs on every ready
   * tunnel, when the worker reports a change while one is up, and again
   * later when the computer did not answer (`schedulePushResync`).
   */
  private resyncPush(): void {
    const tunnel = this.tunnel
    if (!tunnel || this.phase !== "app" || this.pushResyncing) return
    this.clearPushResyncTimer()
    this.pushResyncing = true
    void resyncPush({
      mark: pushResyncMark,
      clear: clearPushResync,
      call: (command, args) => tunnelCall(tunnel, command, args),
      pushManager: browserPushManager,
    }).then((outcome) => {
      this.pushResyncing = false
      if (outcome === "retry") {
        this.pushResyncDue = true
        this.schedulePushResync()
      } else {
        this.pushResyncDue = false
        this.pushResyncFailures = 0
      }
    })
  }

  /**
   * Retries a report the computer did not answer (`pushResyncDelay`), only
   * while the tunnel is up and the page visible: a lost tunnel retries on
   * its next ready, a hidden page once it is shown again.
   */
  private schedulePushResync(): void {
    this.clearPushResyncTimer()
    if (!this.pushResyncDue || this.pushResyncing) return
    if (!this.tunnel || this.phase !== "app" || !pageVisible()) return
    const delay = pushResyncDelay(this.pushResyncFailures)
    this.pushResyncFailures += 1
    this.pushResyncTimer = setTimeout(() => {
      this.pushResyncTimer = null
      if (pageVisible()) this.resyncPush()
    }, delay)
  }

  private clearPushResyncTimer(): void {
    if (this.pushResyncTimer !== null) clearTimeout(this.pushResyncTimer)
    this.pushResyncTimer = null
  }

  private renameStoredHost(record: HostRecord): void {
    const hostName = this.hostName
    this.record = { ...record, hostName }
    this.hosts = this.hosts.map((h) =>
      h.hostId === record.hostId ? { ...h, hostName } : h
    )
    // Best effort: only the name shown until the next connection.
    void updateHostName(record.hostId, record.tag, hostName).catch(
      () => undefined
    )
  }

  /**
   * A new App frame, under the "opening" screen until its App says hello:
   * its first page and scripts come through the tunnel, which can take a
   * while, and an empty frame meanwhile looks like nothing is happening.
   */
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
    frame.addEventListener("load", () => {
      setTimeout(() => {
        if (this.frame === frame) this.revealFrame()
      }, FRAME_LOAD_GRACE_MS)
    })
    frame.src = "/"
    this.frame = frame
    this.frameGreeted = false
    this.frameCovered = true
    this.frameBytes = 0
    this.view.showApp(frame, {
      kind: "opening",
      hostName: this.displayHostName(),
    })
  }

  /**
   * The App said which language Codeg is shown in: the Shell's next
   * screens and banners, and its next start, use it too.
   */
  private useLocale(tag: string): void {
    const locale = supportedLocale(tag)
    if (locale) this.env.setLocale(locale)
  }

  private revealFrame(): void {
    if (!this.frameCovered) return
    this.frameCovered = false
    this.view.revealApp()
  }

  private onFrameBytes(count: number): void {
    if (!this.frameCovered) return
    this.frameBytes += count
    this.view.setOpeningProgress(this.frameBytes)
  }

  private onTunnelClosed(tunnel: Tunnel): void {
    if (this.tunnel !== tunnel) return
    this.tunnel = null
    // A report waiting to be retried goes again on the next ready.
    this.clearPushResyncTimer()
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
    // A hidden page reconnects when it is shown again (`wake()`).
    if (!pageVisible()) return
    if (bye === null) {
      void this.connect()
    } else {
      this.retryTimer = setTimeout(() => {
        this.retryTimer = null
        if (pageVisible()) void this.connect()
      }, BYE_RETRY_DELAY_MS)
    }
  }

  /** Drops the tunnel, the App frame and any attempt in progress. */
  private teardown(): void {
    this.attempt?.abort()
    this.attempt = null
    this.clearRetry()
    this.clearPushResyncTimer()
    const tunnel = this.tunnel
    this.tunnel = null
    tunnel?.close()
    this.bridge.reset()
    this.fetches.abortAll()
    this.frame?.remove()
    this.frame = null
    this.frameGreeted = false
    this.frameCovered = false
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
    // The push subscription was made for that pairing.
    if (shown && (await forgetHost(shown).catch(() => false))) {
      this.endPushSubscription()
    }
    this.record = await loadHost().catch(() => null)
    this.hosts = await loadHosts().catch(() => [])
    this.hostName = ""
    this.lastFailure = null
    if (this.selfHosted() && this.hosts.length > 1) {
      this.showChooser(false)
    } else {
      this.showLanding()
    }
  }

  /** Switches to another paired computer stored at this origin. */
  private async switchHost(hostId: string, force = false): Promise<void> {
    if (this.record?.hostId === hostId && this.phase === "app" && this.tunnel) {
      return
    }
    const next = await selectHost(hostId).catch(() => null)
    if (!next) {
      this.hosts = await loadHosts().catch(() => [])
      this.showLanding()
      return
    }
    this.teardown()
    this.record = next
    this.hosts = await loadHosts().catch(() => [next])
    this.hostName = next.hostName
    this.retryCount = 0
    this.lastFailure = null
    applyHostName(next.hostName)
    await this.acquire(next.hostId, force)
  }

  /** Removes a paired computer from the multi-host list. */
  private async removeHostById(hostId: string): Promise<void> {
    const target = this.hosts.find((h) => h.hostId === hostId)
    if (!target) return
    const removingCurrent = this.record?.hostId === hostId
    if (removingCurrent) this.teardown()
    const dropped = await forgetHost({
      hostId: target.hostId,
      tag: target.tag,
    }).catch(() => false)
    if (dropped) {
      await forgetDeviceKey(target.hostId).catch(() => undefined)
      if (removingCurrent) this.endPushSubscription()
    }
    this.hosts = await loadHosts().catch(() => [])
    this.record = await loadHost().catch(() => null)
    this.hostName = ""
    this.lastFailure = null
    if (this.selfHosted() && this.hosts.length > 1) {
      this.showChooser(false)
    } else if (this.record) {
      await this.acquire(this.record.hostId, false)
    } else {
      this.showLanding()
    }
  }

  private showChooser(forceTakeover: boolean): void {
    this.phase = "landing"
    applyHostName(null)
    this.view.show({
      kind: "chooser",
      hosts: this.hosts.map((h) => ({
        hostId: h.hostId,
        hostName: h.hostName || this.t("common.computer"),
      })),
      lastHostId: this.record?.hostId ?? null,
      onSelect: (id) => void this.switchHost(id, forceTakeover),
      onAdd: () => this.showLanding(),
      onRemove: (id) => void this.removeHostById(id),
    })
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
    applyHostName(this.record?.hostName ?? null)
    const storedHosts =
      this.selfHosted() && this.hosts.length > 0
        ? this.hosts.map((h) => ({
            hostId: h.hostId,
            hostName: h.hostName || this.t("common.computer"),
          }))
        : undefined
    this.view.show({
      kind: "landing",
      storedHostName: this.record ? this.record.hostName : null,
      storedHosts,
      storageVolatile: this.storageVolatile,
      // Safari in an iOS tab: its storage goes after 7 days unused, a Home
      // Screen app's stays.
      install: this.env.offersInstall(),
      onConnectStored: () => this.reconnectStored(),
      onSelectHost: (id) => void this.switchHost(id),
      onPaste: (link) => this.onPaste(link),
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
    } else if (kind !== "outdated") {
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
    const hint = retrying && this.offlineHint
    const paste = retrying ? this.pasteAction() : null
    if (paste) actions.push(paste)
    if (this.selfHosted() && this.hosts.length > 1) {
      actions.push({
        label: this.t("action.switchComputer"),
        onClick: () => {
          this.teardown()
          this.showChooser(false)
        },
      })
    }
    if (this.record) actions.push(forget)
    this.view.show({
      kind: "error",
      error: kind,
      hostName: this.displayHostName(),
      retrying,
      actions,
      note: hint ? this.t("hint.hostLongOffline") : null,
    })
  }
}
