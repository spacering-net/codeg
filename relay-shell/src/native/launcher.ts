/**
 * The launcher: the app's own page, where it starts and where it comes back
 * to between computers. It lists the computers, adds one, and opens one.
 * Opening a computer hands the WebView to that computer's own `/mobile`
 * page (the app navigates it), so nothing of Codeg's UI lives here.
 *
 * Nothing here waits in the user's way: a computer is opened from its row in
 * the list (with a way to cancel, and the other computers still a tap
 * away), and when it cannot be reached the row says why. Each row has a dot
 * for whether its computer answers, checked whenever the list is shown.
 *
 * A cold start opens the computer used last (or the only one) right away,
 * from the list; coming back from a computer (`?from=<id>`, set before
 * leaving and by the computer's "switch" button) does not, nor does a start
 * with a pairing link waiting. A computer whose page could not be loaded
 * sends the WebView back here with `?from=<id>&error=<code>`, shown on its
 * row.
 *
 * A tapped notification opens its computer (whose page then shows the
 * conversation) instead of the one used last: the app hands it here
 * (`takePushOpen`), after bringing the WebView back with `?from=push` when
 * another computer's page was up. A pairing link waiting goes first.
 *
 * Adding a computer: scan the code its "Add device" dialog shows (or paste
 * the link), compare the verification code (relay), and allow the phone on
 * the computer; or type its address and access token. The code scanned with
 * the phone's camera app (or the link tapped) opens the app, which hands
 * the link here (`takeLink`): it is added the same way. The app then adds
 * the computer's other route by itself, so a row may show both (LAN and
 * relay); its menu then picks which one opens it (automatic: the LAN when
 * the computer answers there at once).
 *
 * Adding from SpaceRing: after signing in to the SpaceRing account the
 * computers use for the relay (in the system browser), its computers are
 * listed; one tap asks the chosen one to let this phone in, and the user
 * allows it there (no code to compare: the computer knows the request came
 * from its own account). A computer already added opens instead; one whose
 * Codeg is too old to be added this way says so.
 *
 * The computers the previous Codeg app (the native one this app replaced)
 * kept are listed under the computers until they are added: whenever the
 * list is shown, those that answer are added (`importPending`). A plain
 * http:// one waits for the user's "Use anyway" first, like any http://
 * address (`allowPlaintext`).
 */
import { h } from "../ui/dom.ts"
import { icon, type IconName } from "../ui/icons.ts"
import { codegMark } from "./mark.ts"
import type { NativeKey, T } from "./i18n.ts"
import {
  asCommandError,
  isCancelled,
  type CommandError,
  type HostView,
  type ImportResult,
  type LauncherState,
  type Native,
  type PendingImport,
  type RoutePreference,
  type ScanView,
  type OpenProgress,
  type SrnHost,
  type SrnUser,
} from "./ipc.ts"

interface AddValues {
  address: string
  token: string
  name: string
}

type Screen =
  | { kind: "busy"; text: string; cancel: boolean }
  | { kind: "opening"; host: HostView }
  | { kind: "list"; menu: string | null }
  | { kind: "add"; values: AddValues; error: CommandError | null }
  | { kind: "plaintext"; values: AddValues }
  | { kind: "plaintext-scan"; view: Extract<ScanView, { kind: "direct" }> }
  | { kind: "plaintext-import"; pending: PendingImport }
  | { kind: "verify"; view: Extract<ScanView, { kind: "relay" }> }
  | { kind: "approve"; view: Extract<ScanView, { kind: "direct" }> }
  | { kind: "confirm-remove"; host: HostView }
  | { kind: "plaintext-route"; host: HostView }
  | { kind: "rename"; host: HostView }
  | { kind: "error"; error: CommandError; retryScan: boolean }
  | { kind: "scanning" }
  | { kind: "srn-sign-in"; linksBlocked: boolean }
  | { kind: "srn-list"; user: SrnUser; hosts: SrnHost[] }
  | { kind: "srn-approve"; hostName: string }
  | { kind: "srn-error"; error: CommandError; name: string | null }

/** What the list shows on a computer's row besides its name. */
interface RowState {
  status: "checking" | "online" | "offline" | null
  opening: boolean
  error: CommandError | null
}

interface ErrorCopy {
  title: NativeKey
  body: NativeKey
  icon: IconName
}

const ERROR_COPY: Record<string, ErrorCopy> = {
  unreachable: {
    title: "error.unreachable.title",
    body: "error.unreachable.body",
    icon: "wifiOff",
  },
  host_offline: {
    title: "error.hostOffline.title",
    body: "error.hostOffline.body",
    icon: "wifiOff",
  },
  certificate: {
    title: "error.certificate.title",
    body: "error.certificate.body",
    icon: "lock",
  },
  unauthorized: {
    title: "error.unauthorized.title",
    body: "error.unauthorized.body",
    icon: "alert",
  },
  revoked: {
    title: "error.revoked.title",
    body: "error.revoked.body",
    icon: "alert",
  },
  devices_full: {
    title: "error.devicesFull.title",
    body: "error.devicesFull.body",
    icon: "alert",
  },
  page_timeout: {
    title: "error.pageTimeout.title",
    body: "error.pageTimeout.body",
    icon: "alert",
  },
  host_too_old: {
    title: "error.hostTooOld.title",
    body: "error.hostTooOld.body",
    icon: "alert",
  },
  not_codeg: {
    title: "error.notCodeg.title",
    body: "error.notCodeg.body",
    icon: "alert",
  },
  invalid_url: {
    title: "error.invalidUrl.title",
    body: "error.invalidUrl.body",
    icon: "alert",
  },
  denied: {
    title: "error.denied.title",
    body: "error.denied.body",
    icon: "alert",
  },
  approval_timeout: {
    title: "error.approvalTimeout.title",
    body: "error.approvalTimeout.body",
    icon: "alert",
  },
  link_expired: {
    title: "error.linkExpired.title",
    body: "error.linkExpired.body",
    icon: "scan",
  },
  pairing_used: {
    title: "error.linkExpired.title",
    body: "error.linkExpired.body",
    icon: "scan",
  },
  invalid_link: {
    title: "error.scanInvalid.title",
    body: "error.scanInvalid.body",
    icon: "scan",
  },
  scan_invalid: {
    title: "error.scanInvalid.title",
    body: "error.scanInvalid.body",
    icon: "scan",
  },
  scan_unrecognized: {
    title: "error.scanUnrecognized.title",
    body: "error.scanUnrecognized.body",
    icon: "scan",
  },
  rate_limited: {
    title: "error.rateLimited.title",
    body: "error.rateLimited.body",
    icon: "alert",
  },
  direct_off: {
    title: "error.directOff.title",
    body: "error.directOff.body",
    icon: "alert",
  },
  camera_denied: {
    title: "error.cameraDenied.title",
    body: "error.cameraDenied.body",
    icon: "scan",
  },
  camera_unavailable: {
    title: "error.cameraUnavailable.title",
    body: "error.cameraUnavailable.body",
    icon: "scan",
  },
  local_network: {
    title: "error.localNetwork.title",
    body: "error.localNetwork.body",
    icon: "wifiOff",
  },
  no_token: {
    title: "error.noToken.title",
    body: "error.noToken.body",
    icon: "alert",
  },
  already_added: {
    title: "error.alreadyAdded.title",
    body: "error.alreadyAdded.body",
    icon: "laptop",
  },
  plaintext_not_accepted: {
    title: "error.plaintextPending.title",
    body: "error.plaintextPending.body",
    icon: "lock",
  },
  over_limit: {
    title: "error.devicesFull.title",
    body: "error.devicesFull.body",
    icon: "alert",
  },
  host_identity: {
    title: "error.hostIdentity.title",
    body: "error.hostIdentity.body",
    icon: "lock",
  },
  host_outdated: {
    title: "error.hostOutdated.title",
    body: "error.hostOutdated.body",
    icon: "alert",
  },
  relay_outdated: {
    title: "error.relayOutdated.title",
    body: "error.relayOutdated.body",
    icon: "wifiOff",
  },
  ticket_refused: {
    title: "error.ticketRefused.title",
    body: "error.ticketRefused.body",
    icon: "lock",
  },
  srn_unreachable: {
    title: "error.srnUnreachable.title",
    body: "error.srnUnreachable.body",
    icon: "wifiOff",
  },
  srn_unexpected: {
    title: "error.srnUnexpected.title",
    body: "error.srnUnexpected.body",
    icon: "alert",
  },
  srn_denied: {
    title: "error.srnDenied.title",
    body: "error.srnDenied.body",
    icon: "alert",
  },
  srn_signed_out: {
    title: "error.srnSignedOut.title",
    body: "error.srnSignedOut.body",
    icon: "lock",
  },
  srn_links_not_verified: {
    title: "error.srnLinks.title",
    body: "error.srnLinks.body",
    icon: "alert",
  },
  srn_unsupported: {
    title: "error.srnUnsupported.title",
    body: "error.srnUnsupported.body",
    icon: "alert",
  },
  srn_host_not_found: {
    title: "error.srnHostNotFound.title",
    body: "error.srnHostNotFound.body",
    icon: "laptop",
  },
}

/** The choices of a computer's "Connect via", in menu order. */
const ROUTE_CHOICES: { pref: RoutePreference; label: NativeKey }[] = [
  { pref: "auto", label: "list.routeAuto" },
  { pref: "direct", label: "list.routeLan" },
  { pref: "relay", label: "list.routeRelay" },
]

const GENERIC_COPY: ErrorCopy = {
  title: "error.generic.title",
  body: "error.generic.body",
  icon: "alert",
}

export function errorCopy(code: string): ErrorCopy {
  return ERROR_COPY[code] ?? GENERIC_COPY
}

/** {@link errorCopy} in the words of the phone's own settings. */
function errorCopyOn(platform: string | undefined, code: string): ErrorCopy {
  const copy = errorCopy(code)
  return code === "local_network" && platform === "android"
    ? { ...copy, body: "error.localNetwork.bodyAndroid" }
    : copy
}

/** Errors the system settings fix (a permission the app was refused). */
function needsSettings(code: string): boolean {
  return code === "camera_denied" || code === "local_network"
}

/** The badge of a computer with both routes: which one opens it. */
function routeBadge(pref: RoutePreference): NativeKey {
  switch (pref) {
    case "direct":
      return "list.routeLanOnly"
    case "relay":
      return "list.routeRelayOnly"
    case "auto":
      return "list.routeBoth"
  }
}

/** Errors after which the computer no longer takes this phone. */
function isRevocation(code: string): boolean {
  return code === "unauthorized" || code === "revoked"
}

/** "the computer is offline" → "The computer is offline" (no-op without case). */
function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1)
}

/** A pasted relay pairing link or direct invitation (not an address). */
export function looksLikeLink(text: string): boolean {
  return /#(pair|d)=/.test(text)
}

export interface LauncherEnv {
  /** `location.search` at start. */
  search: string
  /** Replaces the launcher's address (no new history entry). */
  replaceUrl: (search: string) => void
  /**
   * Takes Android's back button while the camera is up: `onBack` runs
   * instead of the page going back. Call the returned function when done.
   */
  holdBack: (onBack: () => void) => () => void
  /** The launcher's language (region names follow it); English if unset. */
  locale?: string
}

/** The app's privacy policy (`sites/codeg-app/public/privacy.html`). */
export const PRIVACY_URL = "https://codeg.app/privacy"

const EMPTY_VALUES: AddValues = { address: "", token: "", name: "" }

export class Launcher {
  private state: LauncherState | null = null
  private screenNow: Screen = { kind: "busy", text: "", cancel: false }
  private rows = new Map<string, RowState>()
  /**
   * Bumped whenever a flow (adding, opening) starts or is abandoned: a late
   * answer for an old one is dropped. Re-rendering does not bump it.
   */
  private flow = 0
  /** Ends the running camera scan as cancelled (see `cancelScan`). */
  private endScan: (() => void) | null = null
  /** The previous Codeg app's computers not added yet. */
  private pending: PendingImport[] = []
  /** Adding those is under way (`importPending`). */
  private importing = false
  /** Those being added right now: not to be forgotten meanwhile. */
  private readonly adding = new Set<string>()
  /**
   * `start` has taken the pairing link the app started with, if any: links
   * are taken as they come from now on.
   */
  private ready = false
  /** A link came while `start` was still deciding (see `takeLink`). */
  private nudged = false
  /** A tapped notification came meanwhile (see `takePushOpen`). */
  private pushNudged = false

  private readonly root: HTMLElement
  private readonly native: Native
  private readonly t: T
  private readonly env: LauncherEnv

  constructor(root: HTMLElement, native: Native, t: T, env: LauncherEnv) {
    this.root = root
    this.native = native
    this.t = t
    this.env = env
  }

  /** The phone can scan (the camera plugin exists only there). */
  private get canScan(): boolean {
    const platform = this.state?.platform
    return platform === "ios" || platform === "android"
  }

  async start(): Promise<void> {
    const params = new URLSearchParams(this.env.search)
    const from = params.get("from")
    const error = params.get("error")
    if (!(await this.refresh())) return
    await this.loadPending()
    const state = this.state
    if (from && error) this.row(from).error = { code: error, detail: "" }
    // Nothing is drawn until it is clear what the start opens (the page's
    // own loading state stays meanwhile): the list shows only if it stays.
    void this.importPending()
    // A pairing link the app was opened with is added instead of opening a
    // computer; one that came while starting (`nudged`) too.
    let took = await this.addFromLink()
    this.ready = true
    if (!took && this.nudged) took = await this.addFromLink()
    this.nudged = false
    if (took) {
      this.checkStatuses(null)
      return
    }
    // Then the computer of a tapped notification, instead of the last one.
    let tapped = await this.openFromPush()
    if (tapped === null && this.pushNudged) tapped = await this.openFromPush()
    this.pushNudged = false
    if (tapped !== null) {
      this.checkStatuses(tapped)
      return
    }
    if (!from && state) {
      // The last computer, if its page loaded then; else the only one, if
      // none was ever opened.
      const last = state.hosts.find((host) => host.id === state.autoOpen)
      const only =
        state.hosts.length === 1 && state.lastOpened === null
          ? state.hosts[0]
          : undefined
      const target = last ?? only
      if (target) {
        void this.open(target, true)
        this.checkStatuses(target.id)
        return
      }
    }
    this.showList()
    this.checkStatuses(null)
  }

  /** Back on the launcher through the history (the page came from bfcache). */
  async resume(): Promise<void> {
    this.flow += 1
    this.ready = true
    for (const row of this.rows.values()) row.opening = false
    if (await this.refresh()) {
      this.showList()
      this.checkStatuses(null)
      void this.importPending()
      if (!(await this.addFromLink())) await this.openFromPush()
    }
  }

  /**
   * The app has a pairing link waiting (the system opened the app with
   * it): its computer is added. Before `start` has decided what to show,
   * `start` takes it.
   */
  async takeLink(): Promise<void> {
    if (this.ready) await this.addFromLink()
    else this.nudged = true
  }

  /**
   * The user tapped a notification: its computer is opened. Before `start`
   * has decided what to show, `start` takes it.
   */
  async takePushOpen(): Promise<void> {
    if (this.ready) await this.openFromPush()
    else this.pushNudged = true
  }

  /**
   * Opens the computer of the tapped notification, if one waits and is in
   * the list: it takes over from the camera or another computer being
   * opened. Its id; null when none was opened.
   */
  private async openFromPush(): Promise<string | null> {
    let id: string | null
    try {
      id = await this.native.takePushOpen()
    } catch {
      return null
    }
    if (id === null) return null
    const host = this.state?.hosts.find((h) => h.id === id)
    if (!host) return null
    this.cancelScan()
    void this.open(host, true)
    return host.id
  }

  /**
   * Adds the computer of the waiting pairing link, if any, as a scanned
   * code: it takes over from whatever was under way (the camera, opening a
   * computer, another pairing). Whether there was one.
   */
  private async addFromLink(): Promise<boolean> {
    let link: string | null
    try {
      link = await this.native.takeLink()
    } catch {
      return false
    }
    if (link === null) return false
    this.cancelScan()
    // The app stops opening a computer when it starts reading the link.
    for (const row of this.rows.values()) row.opening = false
    void this.pairFrom(link)
    return true
  }

  // ---- The previous app's computers --------------------------------------

  private async loadPending(): Promise<void> {
    try {
      this.pending = await this.native.pendingImports()
    } catch {
      // Not worth an error screen: the computers list is what matters.
      this.pending = []
    }
  }

  /** Adds those of the previous app's computers that answer now. */
  private async importPending(): Promise<void> {
    if (this.importing) return
    const ids = this.pending
      .filter((p) => p.failed === null && !p.needsConsent)
      .map((p) => p.id)
    if (ids.length === 0) return
    this.importing = true
    for (const id of ids) this.adding.add(id)
    this.redrawList()
    try {
      await this.applyImport(await this.native.importPending())
    } catch {
      // Tried again the next time the list shows.
    } finally {
      this.importing = false
      for (const id of ids) this.adding.delete(id)
      this.redrawList()
    }
  }

  /** The user agreed to plain http:// for `id`: adds it now if it answers. */
  private async allowPlaintext(id: string): Promise<void> {
    this.adding.add(id)
    this.showList()
    try {
      await this.applyImport(await this.native.allowPlaintextImport(id))
    } catch (err) {
      this.adding.delete(id)
      this.show({ kind: "error", error: asCommandError(err), retryScan: false })
      return
    }
    this.adding.delete(id)
    this.redrawList()
  }

  private async applyImport(result: ImportResult): Promise<void> {
    this.pending = result.pending
    if (result.imported > 0 && (await this.refresh())) {
      // The added computers' dots.
      for (const host of this.state?.hosts ?? []) {
        if (!this.rows.get(host.id)?.status) this.checkStatus(host.id)
      }
    }
  }

  private async forgetPending(id: string): Promise<void> {
    // The app would wait for the pairing under way anyway.
    if (this.adding.has(id)) return
    try {
      this.pending = await this.native.forgetPending(id)
    } catch (err) {
      const error = asCommandError(err)
      // An import got to it first: it is a computer now (Back shows it).
      if (error.code === "already_added") {
        this.pending = this.pending.filter((p) => p.id !== id)
      }
      this.show({ kind: "error", error, retryScan: false })
      return
    }
    this.redrawList()
  }

  private async refresh(): Promise<boolean> {
    try {
      this.state = await this.native.state()
      return true
    } catch (err) {
      this.show({ kind: "error", error: asCommandError(err), retryScan: false })
      return false
    }
  }

  private row(id: string): RowState {
    let row = this.rows.get(id)
    if (!row) {
      row = { status: null, opening: false, error: null }
      this.rows.set(id, row)
    }
    return row
  }

  private show(screen: Screen): void {
    this.screenNow = screen
    this.root.replaceChildren(this.render(screen))
    const focus = this.root.querySelector<HTMLElement>("[data-autofocus]")
    focus?.focus()
  }

  private showList(menu: string | null = null): void {
    this.show({ kind: "list", menu })
  }

  /** Re-renders the list if it is on screen (keeping an open menu). */
  private redrawList(): void {
    if (this.screenNow.kind === "list") this.showList(this.screenNow.menu)
  }

  /** Asks every computer (but `skip`, being opened) whether it answers. */
  private checkStatuses(skip: string | null): void {
    for (const host of this.state?.hosts ?? []) {
      if (host.id !== skip) this.checkStatus(host.id)
    }
    this.redrawList()
  }

  private checkStatus(id: string): void {
    const row = this.row(id)
    row.status = "checking"
    void this.native.status(id).then(
      (status) => {
        row.status = status.online ? "online" : "offline"
        this.redrawList()
      },
      () => {
        row.status = null
        this.redrawList()
      }
    )
  }

  // ---- Opening -----------------------------------------------------------

  /**
   * Opens `host`: on its row in the list, or, opened on its own (`alone`: a
   * cold start, a tapped notification), on the opening screen instead of
   * the list. Either way a failure ends on the list, the error on its row.
   */
  async open(host: HostView, alone = false): Promise<void> {
    // Going back from the computer's page lands on the list, not on
    // another automatic open.
    this.env.replaceUrl(`?from=${encodeURIComponent(host.id)}`)
    const flow = ++this.flow
    for (const row of this.rows.values()) row.opening = false
    const row = this.row(host.id)
    row.opening = true
    row.error = null
    if (alone) this.show({ kind: "opening", host })
    else this.redrawList()
    try {
      // On success the app takes the WebView to the computer's page.
      await this.native.open(host.id)
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      row.opening = false
      const error = asCommandError(err)
      row.error = error
      row.status = "offline"
      this.backToList()
    }
  }

  /**
   * The computer being opened was reached, and its page is downloaded to
   * the phone (its first opening, or a new version): how many files of how
   * many. From the list too, this is a wait worth a screen of its own.
   */
  progress({ id, done, total }: OpenProgress): void {
    const host = this.state?.hosts.find((host) => host.id === id)
    if (!host || !this.row(id).opening || total <= 0) return
    if (this.screenNow.kind !== "opening") this.show({ kind: "opening", host })
    const text = this.root.querySelector(".boot-text")
    const bar = this.root.querySelector<HTMLElement>(".boot-progress")
    if (!text || !bar) return
    text.textContent = this.t("opening.downloading")
    bar.hidden = false
    const share = Math.round((Math.min(done, total) / total) * 100)
    ;(bar.firstElementChild as HTMLElement).style.width = `${share}%`
  }

  private cancelOpen(host: HostView): void {
    this.flow += 1
    this.row(host.id).opening = false
    void this.native.cancel()
    this.backToList()
  }

  /** The list again: from the opening screen, or redrawn if it is shown. */
  private backToList(): void {
    if (this.screenNow.kind === "opening") this.showList()
    else this.redrawList()
  }

  // ---- Adding ------------------------------------------------------------

  /**
   * The camera shows behind this page while it scans: the page goes
   * transparent but for the frame, a hint and the way out (the plugin's own
   * camera view has none), and the system's back cancels too.
   */
  private async scanWithCamera(): Promise<void> {
    const flow = ++this.flow
    this.show({ kind: "scanning" })
    this.setScanning(true)
    const release = this.env.holdBack(() => this.cancelScan())
    const cancelled = new Promise<null>((resolve) => {
      this.endScan = () => resolve(null)
    })
    let text: string | null
    try {
      text = await Promise.race([this.native.scanCode(), cancelled])
    } catch (err) {
      if (flow === this.flow) {
        this.show({
          kind: "error",
          error: asCommandError(err),
          retryScan: true,
        })
      }
      return
    } finally {
      this.endScan = null
      release()
      this.setScanning(false)
    }
    if (flow !== this.flow) return
    if (text === null) {
      this.showList()
      return
    }
    await this.pairFrom(text)
  }

  /**
   * Stops the camera and leaves the scan without waiting for its answer:
   * the Android plugin never answers a cancelled scan (2.4.4 forgets the
   * call before rejecting it).
   */
  private cancelScan(): void {
    if (this.screenNow.kind !== "scanning") return
    void this.native.cancelScan().catch(() => {})
    this.endScan?.()
  }

  /** The page lets the camera behind it show through. */
  private setScanning(on: boolean): void {
    this.root.ownerDocument.documentElement.classList.toggle("scanning", on)
  }

  /** Adds the computer of a scanned code or a pasted link. */
  private async pairFrom(text: string): Promise<void> {
    const flow = ++this.flow
    this.show({
      kind: "busy",
      text: this.t("scan.busy"),
      cancel: true,
    })
    let view: ScanView
    try {
      view = await this.native.scan(text.trim())
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      this.show({ kind: "error", error: asCommandError(err), retryScan: true })
      return
    }
    if (flow !== this.flow) return
    if (view.kind === "relay") {
      this.show({ kind: "verify", view })
      await this.finishPairing(flow, false)
    } else if (view.plaintext) {
      this.show({ kind: "plaintext-scan", view })
    } else {
      this.show({ kind: "approve", view })
      await this.finishPairing(flow, false)
    }
  }

  private async finishPairing(
    flow: number,
    acceptPlaintext: boolean,
    failed: (error: CommandError) => void = (error) =>
      this.show({ kind: "error", error, retryScan: true })
  ): Promise<void> {
    let host: HostView
    try {
      host = await this.native.pair(acceptPlaintext)
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      failed(asCommandError(err))
      return
    }
    if (flow !== this.flow) return
    await this.refresh()
    // Cancelled, or another flow began, while the list was read.
    if (flow !== this.flow) return
    this.showList()
    await this.open(host)
  }

  private cancelFlow(): void {
    this.flow += 1
    void this.native.cancel()
    void this.resume()
  }

  private async add(
    values: AddValues,
    acceptPlaintext: boolean
  ): Promise<void> {
    const address = values.address.trim()
    const flow = ++this.flow
    this.show({
      kind: "busy",
      text: this.t("add.busy", { address }),
      cancel: true,
    })
    try {
      const host = await this.native.addDirect({
        address,
        token: values.token.trim(),
        name: values.name.trim() || null,
        acceptPlaintext,
      })
      if (flow !== this.flow) return
      await this.refresh()
      if (flow !== this.flow) return
      this.showList()
      await this.open(host)
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      const error = asCommandError(err)
      if (error.code === "plaintext_not_accepted") {
        this.show({ kind: "plaintext", values })
      } else {
        this.show({ kind: "add", values, error })
      }
    }
  }

  // ---- Adding from SpaceRing ---------------------------------------------

  /** The SpaceRing account's computers, or signing in when signed out. */
  private async openSrn(): Promise<void> {
    const flow = ++this.flow
    this.show({ kind: "busy", text: this.t("srn.loading"), cancel: true })
    let user: SrnUser | null
    try {
      user = await this.native.srnAccount()
    } catch (err) {
      if (flow === this.flow) this.srnFailed(asCommandError(err), null)
      return
    }
    if (flow !== this.flow) return
    if (user === null) {
      this.show({ kind: "srn-sign-in", linksBlocked: false })
      return
    }
    await this.loadSrnHosts(flow, user)
  }

  private async loadSrnHosts(flow: number, user: SrnUser): Promise<void> {
    let hosts: SrnHost[]
    try {
      hosts = await this.native.srnHosts(this.env.locale ?? "en")
    } catch (err) {
      if (flow === this.flow) this.srnFailed(asCommandError(err), null)
      return
    }
    if (flow === this.flow) this.show({ kind: "srn-list", user, hosts })
  }

  /**
   * A SpaceRing step failed: signed out (the token expired or was revoked)
   * means signing in again; `name` is the computer, when one was picked.
   */
  private srnFailed(error: CommandError, name: string | null): void {
    if (error.code === "cancelled") return
    if (error.code === "srn_signed_out") {
      this.show({ kind: "srn-sign-in", linksBlocked: false })
      return
    }
    this.show({ kind: "srn-error", error, name })
  }

  /** Signs in in the system browser, then lists the account's computers. */
  private async signInSrn(): Promise<void> {
    const flow = ++this.flow
    this.show({ kind: "busy", text: this.t("srn.signIn.busy"), cancel: true })
    let user: SrnUser
    try {
      user = await this.native.srnSignIn()
    } catch (err) {
      if (flow !== this.flow) return
      const error = asCommandError(err)
      if (error.code === "cancelled") {
        this.show({ kind: "srn-sign-in", linksBlocked: false })
      } else if (error.code === "srn_links_not_verified") {
        // Android does not hand codeg.app links to the app: the answer
        // could never come back. The user lets it in the settings.
        this.show({ kind: "srn-sign-in", linksBlocked: true })
      } else {
        this.srnFailed(error, null)
      }
      return
    }
    if (flow !== this.flow) return
    this.show({ kind: "busy", text: this.t("srn.loading"), cancel: true })
    await this.loadSrnHosts(flow, user)
  }

  private async signOutSrn(): Promise<void> {
    const flow = ++this.flow
    this.show({ kind: "busy", text: this.t("srn.signOut.busy"), cancel: false })
    try {
      await this.native.srnSignOut()
    } catch (err) {
      if (flow === this.flow) this.srnFailed(asCommandError(err), null)
      return
    }
    if (flow === this.flow) {
      this.show({ kind: "srn-sign-in", linksBlocked: false })
    }
  }

  /**
   * A computer of the account: opens it when it was added already, else
   * asks it to let this phone in (a fresh ticket every time), then waits
   * for the user to allow the phone there.
   */
  private async pickSrnHost(host: SrnHost): Promise<void> {
    if (host.added !== null) {
      await this.openAdded(host.added)
      return
    }
    if (!host.canPair) return
    const flow = ++this.flow
    this.show({
      kind: "busy",
      text: this.t("srn.pair.busy", { name: host.name }),
      cancel: true,
    })
    let hostName: string
    try {
      hostName = (await this.native.srnPair(host.hostId)).hostName
    } catch (err) {
      if (flow === this.flow) this.srnFailed(asCommandError(err), host.name)
      return
    }
    if (flow !== this.flow) return
    this.show({ kind: "srn-approve", hostName })
    await this.finishPairing(flow, false, (error) =>
      this.srnFailed(error, hostName)
    )
  }

  /** Opens a computer the list has, from the account's list. */
  private async openAdded(id: string): Promise<void> {
    const flow = ++this.flow
    if (!(await this.refresh()) || flow !== this.flow) return
    const host = this.state?.hosts.find((h) => h.id === id)
    this.showList()
    if (host) await this.open(host)
  }

  // ---- Managing ----------------------------------------------------------

  private async remove(host: HostView): Promise<void> {
    this.show({
      kind: "busy",
      text: this.t("remove.busy", { name: host.name }),
      cancel: false,
    })
    try {
      await this.native.remove(host.id)
    } catch (err) {
      this.show({ kind: "error", error: asCommandError(err), retryScan: false })
      return
    }
    this.rows.delete(host.id)
    if (await this.refresh()) this.showList()
  }

  /**
   * Picks the route a computer with both opens by. A plain http:// LAN
   * route the app added by itself is used only once the user agrees.
   */
  private async chooseRoute(
    host: HostView,
    pref: RoutePreference,
    acceptPlaintext = false
  ): Promise<void> {
    if (
      pref === "direct" &&
      host.plaintext &&
      !host.plaintextAccepted &&
      !acceptPlaintext
    ) {
      this.show({ kind: "plaintext-route", host })
      return
    }
    try {
      await this.native.setRoute(host.id, pref, acceptPlaintext)
    } catch (err) {
      this.show({ kind: "error", error: asCommandError(err), retryScan: false })
      return
    }
    const row = this.row(host.id)
    row.error = null
    if (await this.refresh()) {
      this.showList()
      this.checkStatuses(null)
    }
  }

  private async rename(host: HostView, name: string): Promise<void> {
    try {
      await this.native.rename(host.id, name)
    } catch (err) {
      this.show({ kind: "error", error: asCommandError(err), retryScan: false })
      return
    }
    if (await this.refresh()) this.showList()
  }

  // ---- Rendering ---------------------------------------------------------

  private render(screen: Screen): HTMLElement {
    switch (screen.kind) {
      case "busy":
        return this.renderBusy(screen.text, screen.cancel)
      case "opening":
        return this.renderOpening(screen.host)
      case "list":
        return this.renderList(screen.menu)
      case "add":
        return this.renderAdd(screen.values, screen.error)
      case "plaintext":
        return this.renderPlaintext(
          () => this.show({ kind: "add", values: screen.values, error: null }),
          () => void this.add(screen.values, true)
        )
      case "plaintext-import":
        return this.renderPlaintext(
          () => this.showList(),
          () => void this.allowPlaintext(screen.pending.id)
        )
      case "plaintext-scan":
        return this.renderPlaintext(
          () => this.cancelFlow(),
          () => {
            this.show({ kind: "approve", view: screen.view })
            void this.finishPairing(this.flow, true)
          }
        )
      case "verify":
        return this.renderVerify(screen.view)
      case "approve":
        return this.renderApprove(screen.view)
      case "confirm-remove":
        return this.renderConfirmRemove(screen.host)
      case "plaintext-route":
        return this.renderPlaintext(
          () => this.showList(),
          () => void this.chooseRoute(screen.host, "direct", true)
        )
      case "rename":
        return this.renderRename(screen.host)
      case "error":
        return this.renderError(screen.error, screen.retryScan)
      case "scanning":
        return this.renderScanning()
      case "srn-sign-in":
        return this.renderSrnSignIn(screen.linksBlocked)
      case "srn-list":
        return this.renderSrnList(screen.user, screen.hosts)
      case "srn-approve":
        return this.renderSrnApprove(screen.hostName)
      case "srn-error":
        return this.renderSrnError(screen.error, screen.name)
    }
  }

  private renderScanning(): HTMLElement {
    const t = this.t
    return h(
      "main",
      { class: "scan-overlay" },
      h("p", { class: "scan-hint", text: t("scan.hint") }),
      h("div", { class: "scan-frame", attrs: { "aria-hidden": "true" } }),
      this.button(t("list.cancel"), "secondary", () => this.cancelScan())
    )
  }

  private screen(...children: Node[]): HTMLElement {
    return h("main", { class: "screen" }, ...children)
  }

  private button(
    label: string,
    kind: "primary" | "secondary" | "ghost" | "danger",
    onClick: () => void,
    attrs: Record<string, string> = {}
  ): HTMLButtonElement {
    return h("button", {
      class: `btn btn-${kind}`,
      text: label,
      attrs: { type: "button", ...attrs },
      onClick: () => onClick(),
    })
  }

  private card(
    iconName: IconName | null,
    title: string,
    sub: string | null,
    ...content: (Node | null)[]
  ): HTMLElement {
    return h(
      "section",
      { class: "card" },
      iconName ? h("div", { class: "card-icon" }, icon(iconName)) : null,
      h("h1", { class: "card-title", text: title }),
      sub !== null ? h("p", { class: "card-sub", text: sub }) : null,
      ...content
    )
  }

  private actions(...buttons: HTMLButtonElement[]): HTMLElement {
    return h("div", { class: "actions" }, ...buttons)
  }

  private renderBusy(text: string, cancel: boolean): HTMLElement {
    return this.screen(
      h(
        "section",
        { class: "card" },
        h("div", { class: "spinner", attrs: { "aria-hidden": "true" } }),
        h("p", { class: "card-sub busy-text", text }),
        cancel
          ? this.actions(
              this.button(this.t("list.cancel"), "ghost", () =>
                this.cancelFlow()
              )
            )
          : null
      )
    )
  }

  /**
   * A computer being opened, on a screen of its own: what its page starts
   * with (the icon and the name in the same place), so they read as one wait. After a
   * moment, which computer it is and, later, the way to the list (CSS shows
   * them). `progress` changes it in place.
   */
  private renderOpening(host: HostView): HTMLElement {
    const t = this.t
    return h(
      "main",
      { class: "boot" },
      codegMark("boot-mark"),
      h("p", { class: "boot-name", text: "Codeg" }),
      h(
        "div",
        { class: "boot-status", attrs: { role: "status" } },
        h("p", {
          class: "boot-text",
          text: t("opening.connecting", { name: host.name }),
        }),
        h(
          "div",
          { class: "boot-progress", attrs: { hidden: "" } },
          h("div", {})
        )
      ),
      h(
        "div",
        { class: "boot-list" },
        this.button(t("error.back"), "ghost", () => this.cancelOpen(host))
      )
    )
  }

  /** The two ways to add a computer: scanning first where there is a camera. */
  private addButtons(): HTMLButtonElement[] {
    const t = this.t
    const manual = () =>
      this.show({ kind: "add", values: EMPTY_VALUES, error: null })
    if (!this.canScan) return [this.button(t("list.add"), "primary", manual)]
    return [
      this.button(t("list.scan"), "primary", () => void this.scanWithCamera()),
      this.button(t("list.addSrn"), "secondary", () => void this.openSrn()),
      this.button(t("list.addManual"), "secondary", manual),
    ]
  }

  private renderList(menu: string | null): HTMLElement {
    const t = this.t
    const hosts = this.state?.hosts ?? []
    const about = h(
      "p",
      { class: "about" },
      this.state ? t("list.version", { version: this.state.version }) : null,
      this.state ? " · " : null,
      // Leaving the app: the WebView hands links out to the system browser.
      h("a", { text: t("list.privacy"), attrs: { href: PRIVACY_URL } })
    )
    if (hosts.length === 0 && this.pending.length === 0) {
      return this.screen(
        this.card(
          "laptop",
          t("list.empty.title"),
          t("list.empty.body"),
          h(
            "ol",
            { class: "steps" },
            h("li", { text: t("list.empty.step1") }),
            h("li", { text: t("list.empty.step2") })
          ),
          this.actions(...this.addButtons()),
          about
        )
      )
    }
    const rows = hosts.map((host) => this.renderRow(host, menu === host.id))
    return h(
      "main",
      { class: "list-screen" },
      h("h1", { class: "list-title", text: t("list.title") }),
      rows.length ? h("ul", { class: "hosts" }, ...rows) : null,
      this.renderPending(),
      h(
        "div",
        { class: "list-foot" },
        h("div", { class: "actions" }, ...this.addButtons()),
        about
      )
    )
  }

  private renderRow(host: HostView, menuOpen: boolean): HTMLElement {
    const t = this.t
    const state = this.row(host.id)
    const sub = h("span", { class: "host-sub" })
    if (host.route === "relay") {
      sub.append(h("span", { class: "host-address", text: t("list.relay") }))
    } else if (host.address) {
      sub.append(h("span", { class: "host-address", text: host.address }))
    }
    if (host.route === "both") {
      sub.append(
        h("span", {
          class: "badge badge-quiet badge-route",
          text: t(routeBadge(host.preferred)),
        })
      )
    }
    if (host.plaintext) {
      sub.append(h("span", { class: "badge", text: t("list.plaintext") }))
    }
    if (this.state?.lastOpened === host.id) {
      sub.append(
        h("span", { class: "badge badge-quiet", text: t("list.lastUsed") })
      )
    }
    const dot =
      state.status === null
        ? null
        : h("span", {
            class: `status-dot status-${state.status}`,
            attrs: {
              role: "img",
              "aria-label": t(`list.status.${state.status}`),
            },
          })
    const open = h(
      "button",
      {
        class: "host-open",
        attrs: { type: "button", "aria-busy": String(state.opening) },
        onClick: () => void this.open(host),
      },
      h("span", { class: "host-icon" }, icon("laptop"), dot),
      h(
        "span",
        { class: "host-text" },
        h("span", { class: "host-name", text: host.name }),
        sub
      )
    )
    const trailing = state.opening
      ? h(
          "span",
          { class: "host-opening" },
          h("span", {
            class: "spinner spinner-sm",
            attrs: { "aria-hidden": "true" },
          }),
          this.button(t("list.cancel"), "ghost", () => this.cancelOpen(host), {
            "aria-label": t("list.cancelOpening", { name: host.name }),
          })
        )
      : h("button", {
          class: "host-more",
          text: "⋯",
          attrs: {
            type: "button",
            "aria-label": t("list.more", { name: host.name }),
            "aria-expanded": String(menuOpen),
          },
          onClick: () => this.showList(menuOpen ? null : host.id),
        })
    const row = h(
      "li",
      { class: state.opening ? "host host-busy" : "host" },
      h("div", { class: "host-row" }, open, trailing)
    )
    if (state.error && !state.opening) {
      row.append(this.renderRowError(host, state.error))
    }
    if (menuOpen && !state.opening && host.route === "both") {
      row.append(this.renderRouteMenu(host))
    }
    if (menuOpen && !state.opening) {
      row.append(
        h(
          "div",
          { class: "host-menu" },
          this.button(t("list.rename"), "secondary", () =>
            this.show({ kind: "rename", host })
          ),
          this.button(t("list.remove"), "danger", () =>
            this.show({ kind: "confirm-remove", host })
          ),
          this.button(t("list.cancel"), "ghost", () => this.showList())
        )
      )
    }
    return row
  }

  /** The previous app's computers, under the list until they are added. */
  private renderPending(): HTMLElement | null {
    if (this.pending.length === 0) return null
    const t = this.t
    const rows = this.pending.map((pending) => {
      const name = pending.name.trim() || pending.address
      const sub = h(
        "span",
        { class: "host-sub" },
        h("span", { class: "host-address", text: pending.address })
      )
      const adding = this.adding.has(pending.id)
      // While it waits for "Use anyway", the status says it already.
      if (pending.plaintext && !(pending.needsConsent && !pending.failed)) {
        sub.append(h("span", { class: "badge", text: t("list.plaintext") }))
      }
      // A refused permission: the user can fix that in Settings.
      const refused =
        pending.lastError && needsSettings(pending.lastError)
          ? pending.lastError
          : null
      const settings = refused !== null
      let status: string
      if (pending.failed) status = t(errorCopy(pending.failed).title, { name })
      else if (adding) status = t("import.adding")
      else if (pending.needsConsent) status = t("plaintext.title")
      else if (refused) status = t(errorCopy(refused).title, { name })
      else status = t("import.waiting")
      const actions: HTMLElement[] = []
      if (!pending.failed && !adding && pending.needsConsent) {
        actions.push(
          this.button(t("plaintext.accept"), "secondary", () =>
            this.show({ kind: "plaintext-import", pending })
          )
        )
      } else if (!pending.failed && !adding && settings) {
        actions.push(
          this.button(t("error.openSettings"), "secondary", () => {
            void this.native.openSettings()
          })
        )
      }
      const forget = this.button(
        t("import.forget"),
        "ghost",
        () => void this.forgetPending(pending.id),
        { "aria-label": t("import.forgetLabel", { name }) }
      )
      forget.disabled = adding
      actions.push(forget)
      // The actions go under the text: beside it they leave the name and
      // address a third of a phone's width.
      return h(
        "li",
        { class: "host" },
        h(
          "div",
          { class: "host-row" },
          h(
            "span",
            { class: "host-open pending-host" },
            h("span", { class: "host-icon" }, icon("laptop")),
            h(
              "span",
              { class: "host-text" },
              h("span", { class: "host-name", text: name }),
              sub,
              h("span", {
                class:
                  pending.failed || settings
                    ? "pending-status pending-failed"
                    : "pending-status",
                text: status,
              })
            )
          )
        ),
        h("div", { class: "pending-actions" }, ...actions)
      )
    })
    return h(
      "section",
      { class: "pending" },
      h("h2", { class: "pending-title", text: t("import.title") }),
      h("ul", { class: "hosts" }, ...rows)
    )
  }

  /** "Connect via": which of its two routes opens the computer. */
  private renderRouteMenu(host: HostView): HTMLElement {
    const t = this.t
    return h(
      "div",
      {
        class: "host-menu route-menu",
        attrs: { role: "group", "aria-label": t("list.connectVia") },
      },
      h("span", { class: "label", text: t("list.connectVia") }),
      ...ROUTE_CHOICES.map(({ pref, label }) =>
        this.button(
          t(label),
          pref === host.preferred ? "primary" : "secondary",
          () => void this.chooseRoute(host, pref),
          { "aria-pressed": String(pref === host.preferred) }
        )
      )
    )
  }

  private renderRowError(host: HostView, error: CommandError): HTMLElement {
    const t = this.t
    const copy = errorCopyOn(this.state?.platform, error.code)
    const vars = { name: host.name }
    // Through a relay, what to check is not the computer's address.
    let body = copy.body
    if (error.code === "unreachable" && host.route === "relay") {
      body = "error.unreachableRelay.body"
    } else if (error.code === "unreachable" && host.route === "both") {
      body = "error.unreachableBoth.body"
    }
    const buttons =
      error.code === "plaintext_not_accepted"
        ? [
            this.button(t("plaintext.accept"), "secondary", () =>
              this.show({ kind: "plaintext-route", host })
            ),
          ]
        : [
            this.button(
              t("error.retry"),
              "secondary",
              () => void this.open(host)
            ),
          ]
    if (needsSettings(error.code)) {
      buttons.push(
        this.button(t("error.openSettings"), "secondary", () => {
          void this.native.openSettings()
        })
      )
    }
    if (isRevocation(error.code)) {
      buttons.push(
        this.button(t("error.remove"), "danger", () =>
          this.show({ kind: "confirm-remove", host })
        )
      )
    }
    return h(
      "div",
      { class: "host-error", attrs: { role: "alert" } },
      h("p", { class: "host-error-title", text: t(copy.title, vars) }),
      h("p", { class: "host-error-body", text: t(body, vars) }),
      h("div", { class: "host-error-actions" }, ...buttons)
    )
  }

  private field(label: string, input: HTMLInputElement): HTMLElement {
    return h(
      "label",
      { class: "field" },
      h("span", { class: "label", text: label }),
      input
    )
  }

  private input(
    value: string,
    attrs: Record<string, string>
  ): HTMLInputElement {
    const input = h("input", {
      class: "input",
      attrs: {
        autocapitalize: "off",
        autocomplete: "off",
        autocorrect: "off",
        spellcheck: "false",
        ...attrs,
      },
    })
    input.value = value
    return input
  }

  private renderAdd(
    values: AddValues,
    error: CommandError | null
  ): HTMLElement {
    const t = this.t
    const address = this.input(values.address, {
      type: "text",
      inputmode: "url",
      placeholder: t("add.addressHint"),
      enterkeyhint: "next",
      "data-autofocus": "",
    })
    const token = this.input(values.token, {
      type: "password",
      enterkeyhint: "next",
    })
    const name = this.input(values.name, { type: "text", enterkeyhint: "go" })
    const read = (): AddValues => ({
      address: address.value,
      token: token.value,
      name: name.value,
    })
    let warning: HTMLElement | null = null
    if (error) {
      const copy = errorCopyOn(this.state?.platform, error.code)
      const vars = { name: values.address.trim() }
      warning = h(
        "div",
        { class: "card-warning", attrs: { role: "alert" } },
        icon("alert", "icon-sm"),
        h(
          "span",
          null,
          h("strong", { text: t(copy.title, vars) }),
          " ",
          t(copy.body, vars)
        )
      )
    }
    const form = h(
      "form",
      { class: "form", attrs: { novalidate: "" } },
      warning,
      this.field(t("add.address"), address),
      this.field(t("add.token"), token),
      this.field(t("add.name"), name),
      h(
        "div",
        { class: "actions" },
        h("button", {
          class: "btn btn-primary",
          text: t("add.submit"),
          attrs: { type: "submit" },
        }),
        this.button(t("add.cancel"), "ghost", () => void this.resume())
      )
    )
    form.addEventListener("submit", (event) => {
      event.preventDefault()
      const next = read()
      // A pairing link pasted into the address: add by it.
      if (looksLikeLink(next.address)) {
        void this.pairFrom(next.address)
        return
      }
      if (!next.address.trim() || !next.token.trim()) {
        ;(next.address.trim() ? token : address).focus()
        return
      }
      void this.add(next, false)
    })
    return this.screen(this.card(null, t("add.title"), t("add.body"), form))
  }

  private renderPlaintext(back: () => void, accept: () => void): HTMLElement {
    const t = this.t
    return this.screen(
      this.card(
        "lock",
        t("plaintext.title"),
        t("plaintext.body"),
        this.actions(
          this.button(t("plaintext.back"), "primary", back),
          this.button(t("plaintext.accept"), "danger", accept)
        )
      )
    )
  }

  private renderVerify(
    view: Extract<ScanView, { kind: "relay" }>
  ): HTMLElement {
    const t = this.t
    return this.screen(
      this.card(
        "lock",
        t("verify.title"),
        t("verify.body", { name: view.hostName }),
        h("p", {
          class: "sas",
          text: view.sas,
          attrs: { "aria-label": view.sas.split("").join(" ") },
        }),
        h(
          "p",
          { class: "waiting" },
          h("span", {
            class: "spinner spinner-sm",
            attrs: { "aria-hidden": "true" },
          }),
          h("span", { text: t("verify.waiting") })
        ),
        this.actions(
          this.button(t("list.cancel"), "ghost", () => this.cancelFlow())
        )
      )
    )
  }

  private renderApprove(
    view: Extract<ScanView, { kind: "direct" }>
  ): HTMLElement {
    const t = this.t
    return this.screen(
      this.card(
        "laptop",
        t("approve.title"),
        t("approve.body", { name: view.hostName }),
        h("p", { class: "detail", text: view.address }),
        h(
          "p",
          { class: "waiting" },
          h("span", {
            class: "spinner spinner-sm",
            attrs: { "aria-hidden": "true" },
          }),
          h("span", { text: t("verify.waiting") })
        ),
        this.actions(
          this.button(t("list.cancel"), "ghost", () => this.cancelFlow())
        )
      )
    )
  }

  private renderConfirmRemove(host: HostView): HTMLElement {
    const t = this.t
    return this.screen(
      this.card(
        "laptop",
        t("remove.title", { name: host.name }),
        t("remove.body"),
        this.actions(
          this.button(
            t("remove.confirm"),
            "danger",
            () => void this.remove(host)
          ),
          this.button(t("list.cancel"), "ghost", () => this.showList())
        )
      )
    )
  }

  private renderRename(host: HostView): HTMLElement {
    const t = this.t
    const name = this.input(host.name, {
      type: "text",
      enterkeyhint: "done",
      "data-autofocus": "",
    })
    const form = h(
      "form",
      { class: "form", attrs: { novalidate: "" } },
      this.field(t("add.name"), name),
      h(
        "div",
        { class: "actions" },
        h("button", {
          class: "btn btn-primary",
          text: t("rename.save"),
          attrs: { type: "submit" },
        }),
        this.button(t("list.cancel"), "ghost", () => this.showList())
      )
    )
    form.addEventListener("submit", (event) => {
      event.preventDefault()
      void this.rename(host, name.value)
    })
    return this.screen(this.card(null, t("rename.title"), null, form))
  }

  /** A failure outside the list: loading it, or adding a computer. */
  private renderError(error: CommandError, retryScan: boolean): HTMLElement {
    const t = this.t
    const copy = errorCopyOn(this.state?.platform, error.code)
    // Which computer is not known yet when adding one failed.
    const vars = { name: t("error.someComputer") }
    const buttons: HTMLButtonElement[] = []
    if (needsSettings(error.code)) {
      buttons.push(
        this.button(t("error.openSettings"), "primary", () => {
          void this.native.openSettings()
        })
      )
    } else if (retryScan && this.canScan) {
      buttons.push(
        this.button(
          t("error.scanAgain"),
          "primary",
          () => void this.scanWithCamera()
        )
      )
    }
    buttons.push(
      this.button(
        t("error.back"),
        buttons.length ? "secondary" : "primary",
        () => void this.resume()
      )
    )
    return this.screen(
      this.card(
        copy.icon,
        capitalize(t(copy.title, vars)),
        t(copy.body, vars),
        this.actions(...buttons),
        error.detail ? h("p", { class: "detail", text: error.detail }) : null
      )
    )
  }

  private renderSrnSignIn(linksBlocked: boolean): HTMLElement {
    const t = this.t
    const back = this.button(t("error.back"), "ghost", () => void this.resume())
    if (linksBlocked) {
      return this.screen(
        this.card(
          "alert",
          t("srn.links.title"),
          t("srn.links.body"),
          h(
            "ol",
            { class: "steps" },
            h("li", { text: t("srn.links.step1") }),
            h("li", { text: t("srn.links.step2") }),
            h("li", { text: t("srn.links.step3") })
          ),
          this.actions(
            this.button(t("srn.links.open"), "primary", () => {
              void this.native.srnOpenLinkSettings().catch(() => {})
            }),
            this.button(
              t("srn.links.retry"),
              "secondary",
              () => void this.signInSrn()
            ),
            back
          )
        )
      )
    }
    return this.screen(
      this.card(
        "laptop",
        t("srn.signIn.title"),
        t("srn.signIn.body"),
        this.actions(
          this.button(
            t("srn.signIn.button"),
            "primary",
            () => void this.signInSrn(),
            { "data-autofocus": "" }
          ),
          back
        )
      )
    )
  }

  /** The account's header, and its computers. */
  private renderSrnList(user: SrnUser, hosts: SrnHost[]): HTMLElement {
    const t = this.t
    const number = t("srn.account", { srn: user.srn })
    const account = h(
      "div",
      { class: "srn-account" },
      h(
        "span",
        { class: "srn-account-text" },
        h("span", {
          class: "srn-account-name",
          text: user.name.trim() || number,
        }),
        user.name.trim()
          ? h("span", { class: "srn-account-number", text: number })
          : null
      ),
      this.button(t("srn.signOut"), "secondary", () => void this.signOutSrn())
    )
    const list = hosts.length
      ? h(
          "ul",
          { class: "hosts" },
          ...hosts.map((host) => this.renderSrnRow(host))
        )
      : h("p", { class: "srn-empty", text: t("srn.empty") })
    return h(
      "main",
      { class: "list-screen" },
      h("h1", { class: "list-title", text: t("srn.title") }),
      account,
      hosts.length ? h("p", { class: "srn-hint", text: t("srn.hint") }) : null,
      list,
      h(
        "div",
        { class: "list-foot" },
        h(
          "div",
          { class: "actions" },
          this.button(t("srn.refresh"), "secondary", () => void this.openSrn()),
          this.button(t("error.back"), "ghost", () => void this.resume())
        )
      )
    )
  }

  private renderSrnRow(host: SrnHost): HTMLElement {
    const t = this.t
    const sub = h("span", { class: "host-sub" })
    if (host.region) {
      sub.append(h("span", { class: "srn-region", text: host.region }))
    }
    if (host.added !== null) {
      sub.append(
        h("span", { class: "badge badge-quiet", text: t("srn.added") })
      )
    } else if (host.offline) {
      sub.append(
        h("span", { class: "badge badge-quiet", text: t("srn.offline") })
      )
    }
    const usable = host.added !== null || host.canPair
    const open = h(
      "button",
      {
        class: "host-open",
        attrs: { type: "button" },
        onClick: () => void this.pickSrnHost(host),
      },
      h("span", { class: "host-icon" }, icon("laptop")),
      h(
        "span",
        { class: "host-text" },
        h("span", { class: "host-name", text: host.name }),
        sub,
        usable
          ? null
          : h("span", {
              class: "pending-status pending-failed",
              text: t("srn.outdated"),
            })
      )
    )
    open.disabled = !usable
    return h("li", { class: "host" }, h("div", { class: "host-row" }, open))
  }

  private renderSrnApprove(hostName: string): HTMLElement {
    const t = this.t
    return this.screen(
      this.card(
        "laptop",
        t("srn.approve.title", { name: hostName }),
        t("srn.approve.body"),
        h(
          "p",
          { class: "waiting" },
          h("span", {
            class: "spinner spinner-sm",
            attrs: { "aria-hidden": "true" },
          }),
          h("span", { text: t("verify.waiting") })
        ),
        this.actions(
          this.button(t("list.cancel"), "ghost", () => this.cancelFlow())
        )
      )
    )
  }

  /** A SpaceRing step failed: try again from the account's list. */
  private renderSrnError(
    error: CommandError,
    name: string | null
  ): HTMLElement {
    const t = this.t
    // Nobody answered on the computer in time (`denied (timeout)`).
    const timedOut = error.code === "denied" && /\(timeout\)/.test(error.detail)
    const copy = errorCopy(timedOut ? "approval_timeout" : error.code)
    const vars = { name: name ?? t("error.someComputer") }
    // What to do again is not "scan the code".
    let body = copy.body
    if (error.code === "denied") {
      body = timedOut ? "srn.error.timeout.body" : "srn.error.denied.body"
    }
    return this.screen(
      this.card(
        copy.icon,
        capitalize(t(copy.title, vars)),
        t(body, vars),
        this.actions(
          this.button(t("error.retry"), "primary", () => void this.openSrn()),
          this.button(t("error.back"), "secondary", () => void this.resume())
        ),
        error.detail ? h("p", { class: "detail", text: error.detail }) : null
      )
    )
  }
}
