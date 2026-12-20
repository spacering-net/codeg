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
 * leaving and by the computer's "switch" button) does not. A computer whose
 * page could not be loaded sends the WebView back here with
 * `?from=<id>&error=<code>`, shown on its row.
 *
 * Adding a computer: scan the code its "Add device" dialog shows (or paste
 * the link), compare the verification code (relay), and allow the phone on
 * the computer; or type its address and access token. The app then adds the
 * computer's other route by itself, so a row may show both (LAN and relay);
 * its menu then picks which one opens it (automatic: the LAN when the
 * computer answers there at once).
 *
 * The computers the previous Codeg app (the native one this app replaced)
 * kept are listed under the computers until they are added: whenever the
 * list is shown, those that answer are added (`importPending`). A plain
 * http:// one waits for the user's "Use anyway" first, like any http://
 * address (`allowPlaintext`).
 */
import { h } from "../ui/dom.ts"
import { icon, type IconName } from "../ui/icons.ts"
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
} from "./ipc.ts"

interface AddValues {
  address: string
  token: string
  name: string
}

type Screen =
  | { kind: "busy"; text: string; cancel: boolean }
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
}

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
    this.showList()
    void this.importPending()
    if (!from && state) {
      const last = state.hosts.find((host) => host.id === state.lastOpened)
      const only = state.hosts.length === 1 ? state.hosts[0] : undefined
      const target = last ?? only
      if (target) {
        void this.open(target)
        this.checkStatuses(target.id)
        return
      }
    }
    this.checkStatuses(null)
  }

  /** Back on the launcher through the history (the page came from bfcache). */
  async resume(): Promise<void> {
    this.flow += 1
    for (const row of this.rows.values()) row.opening = false
    if (await this.refresh()) {
      this.showList()
      this.checkStatuses(null)
      void this.importPending()
    }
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

  async open(host: HostView): Promise<void> {
    // Going back from the computer's page lands on the list, not on
    // another automatic open.
    this.env.replaceUrl(`?from=${encodeURIComponent(host.id)}`)
    const flow = ++this.flow
    for (const row of this.rows.values()) row.opening = false
    const row = this.row(host.id)
    row.opening = true
    row.error = null
    this.redrawList()
    try {
      // On success the app takes the WebView to the computer's page.
      await this.native.open(host.id)
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      row.opening = false
      const error = asCommandError(err)
      row.error = error
      row.status = "offline"
      this.redrawList()
    }
  }

  private cancelOpen(host: HostView): void {
    this.flow += 1
    this.row(host.id).opening = false
    void this.native.cancel()
    this.redrawList()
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
    acceptPlaintext: boolean
  ): Promise<void> {
    let host: HostView
    try {
      host = await this.native.pair(acceptPlaintext)
    } catch (err) {
      if (flow !== this.flow || isCancelled(err)) return
      this.show({ kind: "error", error: asCommandError(err), retryScan: true })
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

  /** The two ways to add a computer: scanning first where there is a camera. */
  private addButtons(): HTMLButtonElement[] {
    const t = this.t
    const manual = () =>
      this.show({ kind: "add", values: EMPTY_VALUES, error: null })
    if (!this.canScan) return [this.button(t("list.add"), "primary", manual)]
    return [
      this.button(t("list.scan"), "primary", () => void this.scanWithCamera()),
      this.button(t("list.addManual"), "secondary", manual),
    ]
  }

  private renderList(menu: string | null): HTMLElement {
    const t = this.t
    const hosts = this.state?.hosts ?? []
    const about = h("p", {
      class: "about",
      text: this.state
        ? this.t("list.version", { version: this.state.version })
        : "",
    })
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
      if (pending.plaintext) {
        sub.append(h("span", { class: "badge", text: t("list.plaintext") }))
      }
      const adding = this.adding.has(pending.id)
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
          ),
          h("span", { class: "pending-actions" }, ...actions)
        )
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
    const copy = errorCopy(error.code)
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
      const copy = errorCopy(error.code)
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
    const copy = errorCopy(error.code)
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
}
