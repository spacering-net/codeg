/**
 * The Shell's screens. Three layers in the page: the App frame (full
 * viewport once connected), a status banner over it, and a centered card
 * for everything before or instead of the App (pairing, verification code,
 * errors).
 */
import type { MessageKey, Translate } from "../i18n/index.ts"
import type { ShellErrorKind } from "../page/errors.ts"
import { h } from "./dom.ts"
import { formatBytes, formatRemaining, formatSas } from "./format.ts"
import { icon, type IconName } from "./icons.ts"

export interface Action {
  label: string
  onClick: () => void
  kind?: "primary" | "secondary" | "ghost"
}

/** The "add to Home Screen" offer under the pairing form (iOS). */
export interface InstallOffer {
  /** Copies the pairing link; false when the browser refused. */
  onCopy: () => Promise<boolean>
}

export interface HostSummary {
  hostId: string
  hostName: string
}

export type Screen =
  | { kind: "starting" }
  | {
      kind: "chooser"
      hosts: HostSummary[]
      lastHostId: string | null
      onSelect: (hostId: string) => void
      onAdd: () => void
      onRemove: (hostId: string) => void
    }
  | {
      kind: "landing"
      /** The computer this device is still paired with, if any. */
      storedHostName: string | null
      /** All computers paired at this origin, when multi-host is active. */
      storedHosts?: HostSummary[]
      /** This browser cannot keep a pairing past a reload. */
      storageVolatile: boolean
      /**
       * Safari in an iOS tab: say that its storage goes after 7 days unused
       * and show how to add the page to the Home Screen.
       */
      install: boolean
      onConnectStored: () => void
      onSelectHost?: (hostId: string) => void
      /** A pasted pairing link; returns why it was refused, or null. */
      onPaste: (link: string) => string | null
    }
  | {
      kind: "pair-form"
      hostName: string
      deviceName: string
      /** This browser cannot keep a pairing past a reload. */
      storageVolatile: boolean
      install: InstallOffer | null
      onSubmit: (deviceName: string) => void
      onCancel: () => void
    }
  | {
      kind: "replace"
      /** The computer stored at this address now. */
      storedHostName: string
      /** Keeps the existing computer(s) and adds the new one to the list. */
      onKeepBoth?: () => void
      onContinue: () => void
      onCancel: () => void
    }
  | { kind: "connecting"; hostName: string; onCancel: (() => void) | null }
  /** Over the App frame while the App's first page loads through the tunnel. */
  | { kind: "opening"; hostName: string }
  | {
      kind: "sas"
      hostName: string
      sas: string
      /** `Date.now()` value at which the Host stops waiting. */
      deadline: number
      onCancel: () => void
    }
  | { kind: "takeover"; onTakeover: () => void }
  | { kind: "switched"; onOpenHere: () => void }
  | {
      kind: "error"
      error: ShellErrorKind
      hostName: string
      /** The Shell keeps retrying by itself. */
      retrying: boolean
      actions: Action[]
      /** A further line under the actions. */
      note?: string | null
    }

type PairFormScreen = Extract<Screen, { kind: "pair-form" }>
type LandingScreen = Extract<Screen, { kind: "landing" }>

export interface Banner {
  text: string
  actions: Action[]
  /** A further line under the status. */
  note?: string | null
}

interface ErrorCopy {
  title: MessageKey
  body: MessageKey
  icon: IconName
}

const ERROR_KEYS: Record<ShellErrorKind, ErrorCopy> = {
  unknown_device: {
    title: "error.unknownDevice.title",
    body: "error.unknownDevice.body",
    icon: "alert",
  },
  host_offline: {
    title: "error.hostOffline.title",
    body: "error.hostOffline.body",
    icon: "laptop",
  },
  unreachable: {
    title: "error.unreachable.title",
    body: "error.unreachable.body",
    icon: "wifiOff",
  },
  over_limit: {
    title: "error.overLimit.title",
    body: "error.overLimit.body",
    icon: "tabs",
  },
  rate_limited: {
    title: "error.rateLimited.title",
    body: "error.rateLimited.body",
    icon: "alert",
  },
  denied: {
    title: "error.denied.title",
    body: "error.denied.body",
    icon: "alert",
  },
  timeout: {
    title: "error.timeout.title",
    body: "error.timeout.body",
    icon: "alert",
  },
  expired: {
    title: "error.expired.title",
    body: "error.expired.body",
    icon: "scan",
  },
  superseded: {
    title: "error.superseded.title",
    body: "error.superseded.body",
    icon: "scan",
  },
  gate_rejected: {
    title: "error.gateRejected.title",
    body: "error.gateRejected.body",
    icon: "scan",
  },
  interrupted: {
    title: "error.interrupted.title",
    body: "error.interrupted.body",
    icon: "alert",
  },
  bad_link: {
    title: "error.badLink.title",
    body: "error.badLink.body",
    icon: "scan",
  },
  protocol: {
    title: "error.protocol.title",
    body: "error.protocol.body",
    icon: "alert",
  },
  unsupported: {
    title: "error.unsupported.title",
    body: "error.unsupported.body",
    icon: "alert",
  },
  outdated: {
    title: "error.outdated.title",
    body: "error.outdated.body",
    icon: "alert",
  },
  wrong_host: {
    title: "error.wrongHost.title",
    body: "error.wrongHost.body",
    icon: "scan",
  },
  host_identity: {
    title: "error.hostIdentity.title",
    body: "error.hostIdentity.body",
    icon: "alert",
  },
}

function button(action: Action): HTMLButtonElement {
  return h("button", {
    class: `btn btn-${action.kind ?? "secondary"}`,
    text: action.label,
    attrs: { type: "button" },
    onClick: () => action.onClick(),
  })
}

function bannerButton(action: Action): HTMLButtonElement {
  return h("button", {
    class: "banner-action",
    text: action.label,
    attrs: { type: "button" },
    onClick: () => action.onClick(),
  })
}

function smallSpinner(): HTMLElement {
  const attrs = { "aria-hidden": "true" }
  return h("span", { class: "banner-spinner", attrs })
}

function spinner(): HTMLElement {
  return h("div", { class: "spinner", attrs: { "aria-hidden": "true" } })
}

export class ShellView {
  private readonly t: Translate
  private readonly appLayer: HTMLElement
  private readonly banner: HTMLElement
  private readonly screen: HTMLElement
  private ticker: ReturnType<typeof setInterval> | null = null
  /** The "opening" screen's progress line, while it is shown. */
  private progress: HTMLElement | null = null

  constructor(root: HTMLElement, t: Translate) {
    this.t = t
    this.appLayer = h("div", { class: "app-layer" })
    this.banner = h("div", {
      class: "banner",
      attrs: { role: "status", "aria-live": "polite" },
    })
    this.screen = h("main", { class: "screen" })
    this.appLayer.hidden = true
    this.banner.hidden = true
    root.replaceChildren(this.appLayer, this.banner, this.screen)
  }

  /** Shows a card; the App frame (if any) stays loaded but hidden. */
  show(screen: Screen): void {
    this.stopTicker()
    this.setBanner(null)
    this.appLayer.hidden = true
    this.screen.classList.remove("screen-cover")
    this.progress = null
    this.screen.replaceChildren(this.render(screen))
    this.screen.hidden = false
  }

  /**
   * Shows the App frame full-screen. Inserts it once: moving reloads it.
   * With `cover`, that screen stays over the frame, which loads underneath,
   * until `revealApp()`.
   */
  showApp(frame: HTMLIFrameElement, cover: Screen | null = null): void {
    this.stopTicker()
    if (frame.parentNode !== this.appLayer) {
      this.appLayer.replaceChildren(frame)
    }
    this.appLayer.hidden = false
    if (cover) {
      this.screen.classList.add("screen-cover")
      this.screen.replaceChildren(this.render(cover))
      this.screen.hidden = false
    } else {
      this.hideScreen()
    }
  }

  /** Takes away the screen covering the App frame, if there is one. */
  revealApp(): void {
    if (this.screen.classList.contains("screen-cover")) this.hideScreen()
  }

  /** How much of the App the "opening" screen says has arrived. */
  setOpeningProgress(bytes: number): void {
    if (!this.progress || bytes <= 0) return
    this.progress.textContent = this.t("opening.loaded", {
      size: formatBytes(bytes),
    })
  }

  /** Removes the App frame. */
  clearApp(): void {
    this.appLayer.replaceChildren()
    this.appLayer.hidden = true
    this.revealApp()
  }

  private hideScreen(): void {
    this.screen.hidden = true
    this.screen.classList.remove("screen-cover")
    this.screen.replaceChildren()
    this.progress = null
  }

  setBanner(banner: Banner | null): void {
    if (!banner) {
      this.banner.hidden = true
      this.banner.replaceChildren()
      return
    }
    const text = h("span", { class: "banner-text", text: banner.text })
    const buttons = banner.actions.map(bannerButton)
    const note = banner.note
      ? h("span", { class: "banner-note", text: banner.note })
      : null
    this.banner.classList.toggle("banner-wide", note !== null)
    this.banner.replaceChildren(smallSpinner(), text, ...buttons)
    if (note) this.banner.append(note)
    this.banner.hidden = false
  }

  private stopTicker(): void {
    if (this.ticker !== null) clearInterval(this.ticker)
    this.ticker = null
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
      ...content,
      h(
        "p",
        { class: "card-foot" },
        icon("lock", "icon-sm"),
        h("span", { text: this.t("common.e2ee") })
      )
    )
  }

  private actions(list: Action[]): HTMLElement | null {
    if (list.length === 0) return null
    return h("div", { class: "actions" }, ...list.map(button))
  }

  /** A boxed line about a limit of this browser. */
  private warning(text: string): HTMLElement {
    const attrs = { role: "note" }
    const mark = icon("alert", "icon-sm")
    const line = h("span", { text })
    return h("p", { class: "card-warning", attrs }, mark, line)
  }

  /** "Pairings are lost on reload" when they are. */
  private volatileWarning(volatile: boolean): HTMLElement | null {
    return volatile ? this.warning(this.t("storage.volatile")) : null
  }

  private retryingNote(): HTMLElement {
    const text = h("span", { text: this.t("retry.auto") })
    return h("p", { class: "retrying" }, smallSpinner(), text)
  }

  private render(screen: Screen): HTMLElement {
    const t = this.t
    switch (screen.kind) {
      case "starting":
        return this.card(null, t("starting.title"), null, spinner())

      case "chooser": {
        const rows = screen.hosts.map((host) => {
          const isLast = host.hostId === screen.lastHostId
          const pick = h("button", {
            class: isLast
              ? "btn btn-primary chooser-pick"
              : "btn btn-secondary chooser-pick",
            text: host.hostName,
            attrs: { type: "button" },
            onClick: () => screen.onSelect(host.hostId),
          })
          const remove = h("button", {
            class: "chooser-remove",
            text: t("action.removeComputer"),
            attrs: { type: "button" },
            onClick: () => screen.onRemove(host.hostId),
          })
          return h("div", { class: "chooser-row" }, pick, remove)
        })
        const list = h("div", { class: "chooser-list" }, ...rows)
        return this.card(
          "laptop",
          t("chooser.title"),
          t("chooser.body"),
          list,
          this.actions([
            {
              label: t("action.addComputer"),
              onClick: screen.onAdd,
              kind: "ghost",
            },
          ])
        )
      }

      case "landing": {
        const steps = h(
          "ol",
          { class: "steps" },
          h("li", { text: t("landing.step1") }),
          h("li", { text: t("landing.step2") }),
          h("li", { text: t("landing.step3") })
        )
        const stored = screen.storedHostName
        const connect: Action[] = []
        if (
          screen.storedHosts &&
          screen.storedHosts.length > 0 &&
          screen.onSelectHost
        ) {
          const onSelectHost = screen.onSelectHost
          for (const host of screen.storedHosts) {
            connect.push({
              label: t("action.connectTo", { host: host.hostName }),
              onClick: () => onSelectHost(host.hostId),
            })
          }
        } else if (stored !== null) {
          connect.push({
            label: t("action.connectTo", { host: stored }),
            onClick: screen.onConnectStored,
          })
        }
        const note = h("p", { class: "card-note", text: t("landing.trust") })
        const safari = screen.install
          ? h("p", { class: "card-note", text: t("landing.safariStorage") })
          : null
        // The Home Screen app is named after the computer, if there is one.
        const appName = stored ?? "Codeg"
        return this.card(
          "scan",
          t("landing.title"),
          t("landing.body"),
          this.volatileWarning(screen.storageVolatile),
          steps,
          this.pasteForm(screen),
          this.actions(connect),
          safari,
          screen.install ? this.installGuide(appName, null) : null,
          note
        )
      }

      case "pair-form":
        return this.card(
          "laptop",
          t("pair.title", { host: screen.hostName }),
          t("pair.body"),
          this.volatileWarning(screen.storageVolatile),
          this.pairForm(screen),
          screen.install
            ? this.installGuide(screen.hostName, screen.install.onCopy)
            : null
        )

      case "replace": {
        const cancel: Action = {
          label: t("action.cancel"),
          onClick: screen.onCancel,
        }
        const actions: Action[] = []
        if (screen.onKeepBoth) {
          actions.push({
            label: t("action.keepBoth"),
            onClick: screen.onKeepBoth,
            kind: "primary",
          })
          actions.push({
            label: t("action.replaceHost", { host: screen.storedHostName }),
            onClick: screen.onContinue,
          })
        } else {
          actions.push({
            label: t("action.continue"),
            onClick: screen.onContinue,
            kind: "primary",
          })
        }
        actions.push(cancel)
        const note = screen.onKeepBoth
          ? h("p", { class: "card-note", text: t("replace.keepNote") })
          : null
        return this.card(
          "laptop",
          t("replace.title"),
          t("replace.body", { host: screen.storedHostName }),
          this.actions(actions),
          note
        )
      }

      case "connecting": {
        const cancel: Action[] = []
        const onCancel = screen.onCancel
        if (onCancel) {
          cancel.push({ label: t("action.cancel"), onClick: onCancel })
        }
        return this.card(
          "laptop",
          t("connecting.title"),
          screen.hostName,
          spinner(),
          this.actions(cancel)
        )
      }

      case "opening": {
        const progress = h("p", { class: "card-sub opening-progress" })
        this.progress = progress
        return this.card(
          "laptop",
          t("opening.title"),
          screen.hostName,
          spinner(),
          progress,
          h("p", { class: "card-note", text: t("opening.note") })
        )
      }

      case "sas": {
        const cancel = { label: t("action.cancel"), onClick: screen.onCancel }
        return this.card(
          "laptop",
          t("sas.title"),
          t("sas.body"),
          this.sasBlock(screen.sas, screen.deadline),
          this.actions([cancel])
        )
      }

      case "takeover": {
        const open: Action = {
          label: t("action.openHere"),
          onClick: screen.onTakeover,
          kind: "primary",
        }
        return this.card(
          "tabs",
          t("takeover.title"),
          t("takeover.body"),
          this.actions([open])
        )
      }

      case "switched": {
        const open: Action = {
          label: t("action.openHere"),
          onClick: screen.onOpenHere,
          kind: "primary",
        }
        return this.card(
          "tabs",
          t("switched.title"),
          t("switched.body"),
          this.actions([open])
        )
      }

      case "error": {
        const keys = ERROR_KEYS[screen.error]
        const body = t(keys.body, { host: screen.hostName })
        const retrying = screen.retrying ? this.retryingNote() : null
        const note = screen.note
          ? h("p", { class: "card-note", text: screen.note })
          : null
        return this.card(
          keys.icon,
          t(keys.title),
          body,
          retrying,
          this.actions(screen.actions),
          note
        )
      }
    }
  }

  private pairForm(screen: PairFormScreen): HTMLElement {
    const input = h("input", {
      class: "input",
      attrs: {
        id: "device-name",
        type: "text",
        maxlength: "64",
        autocomplete: "off",
        autocapitalize: "words",
        spellcheck: "false",
        enterkeyhint: "go",
      },
    })
    input.value = screen.deviceName
    const label = h("label", {
      class: "label",
      text: this.t("pair.deviceName"),
      attrs: { for: "device-name" },
    })
    const submit = h("button", {
      class: "btn btn-primary",
      text: this.t("pair.submit"),
      attrs: { type: "submit" },
    })
    const cancel = button({
      label: this.t("action.cancel"),
      onClick: screen.onCancel,
    })
    const buttons = h("div", { class: "actions" }, submit, cancel)
    const form = h("form", { class: "form" }, label, input, buttons)
    form.addEventListener("submit", (event) => {
      event.preventDefault()
      screen.onSubmit(input.value)
    })
    return form
  }

  /** "Paste a pairing link": what a Home Screen app pairs with. */
  private pasteForm(screen: LandingScreen): HTMLElement {
    const input = h("input", {
      class: "input",
      attrs: {
        id: "pairing-link",
        type: "url",
        autocomplete: "off",
        autocapitalize: "off",
        spellcheck: "false",
        enterkeyhint: "go",
        placeholder: this.t("paste.placeholder"),
        "aria-label": this.t("paste.placeholder"),
      },
    })
    const submit = h("button", {
      class: "btn btn-primary",
      text: this.t("paste.submit"),
      attrs: { type: "submit" },
    })
    const error = h("p", { class: "form-error", attrs: { role: "alert" } })
    error.hidden = true
    const buttons = h("div", { class: "actions" }, submit)
    const form = h("form", { class: "form" }, input, error, buttons)
    form.addEventListener("submit", (event) => {
      event.preventDefault()
      const refused = screen.onPaste(input.value)
      error.textContent = refused ?? ""
      error.hidden = refused === null
    })
    return form
  }

  /**
   * The secondary "add to Home Screen" link and, opened in place, how to do
   * it: the screen underneath stays as it is. `onCopy` copies the pairing
   * link being used, when there is one.
   */
  private installGuide(
    hostName: string,
    onCopy: (() => Promise<boolean>) | null
  ): HTMLElement {
    const t = this.t
    const steps = h(
      "ol",
      { class: "steps" },
      h("li", { text: t("install.step1") }),
      h("li", { text: t("install.step2") }),
      h("li", { text: t("install.step3", { host: hostName }) }),
      h("li", { text: t("install.step4") })
    )
    const note = h("p", { class: "card-note", text: t("install.note") })
    let actions: HTMLElement | null = null
    if (onCopy) {
      const copy = h("button", {
        class: "btn btn-secondary",
        text: t("install.copy"),
        attrs: { type: "button" },
      })
      copy.addEventListener("click", () => {
        void onCopy().then((ok) => {
          copy.textContent = t(ok ? "install.copied" : "install.copyFailed")
        })
      })
      actions = h("div", { class: "actions" }, copy)
    }
    const summary = h("summary", {
      class: "install-link",
      text: t("install.link"),
    })
    return h("details", { class: "install" }, summary, steps, note, actions)
  }

  private sasBlock(sas: string, deadline: number): HTMLElement {
    const remaining = h("p", { class: "card-sub sas-remaining" })
    const update = () => {
      const left = formatRemaining(deadline - Date.now())
      remaining.textContent = this.t("sas.remaining", { time: left })
    }
    update()
    this.ticker = setInterval(update, 1000)
    return h(
      "div",
      { class: "sas-block" },
      h("div", {
        class: "sas",
        text: formatSas(sas),
        attrs: { "aria-label": sas.split("").join(" ") },
      }),
      remaining
    )
  }
}
