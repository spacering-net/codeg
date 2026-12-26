// @vitest-environment jsdom

import { describe, expect, it, vi } from "vitest"

import { LOCALES } from "../i18n/index.ts"
import { NATIVE_MESSAGES, nativeTranslator, type NativeKey } from "./i18n.ts"
import type {
  CommandError,
  HostView,
  ImportResult,
  LauncherState,
  Native,
  PendingImport,
  ScanView,
  SrnHost,
  SrnUser,
} from "./ipc.ts"
import { scanFailure } from "./ipc.ts"
import { Launcher, PRIVACY_URL, errorCopy, looksLikeLink } from "./launcher.ts"
import {
  MIN_CHROMIUM,
  WEBVIEW_STORE_URL,
  chromiumMajor,
  outdatedWebView,
  renderWebViewGate,
} from "./webview.ts"

const t = nativeTranslator("en")

function host(id: string, extra: Partial<HostView> = {}): HostView {
  return {
    id,
    name: `Mac ${id}`,
    route: "direct",
    preferred: "auto",
    address: `http://10.0.0.${id.length}:3080`,
    plaintext: true,
    plaintextAccepted: true,
    lastOpenedAt: null,
    createdAt: 1,
    hostVersion: "0.57.0",
    ...extra,
  }
}

/** `autoOpen`: the last one opened, unless said otherwise. */
function state(
  hosts: HostView[],
  lastOpened: string | null = null,
  autoOpen: string | null = lastOpened
): LauncherState {
  return { hosts, lastOpened, autoOpen, version: "2.0.0", platform: "ios" }
}

function fakeNative(initial: LauncherState): Native & {
  current: LauncherState
} {
  const native = {
    current: initial,
    state: vi.fn(async () => native.current),
    addDirect: vi.fn(),
    scan: vi.fn(),
    pair: vi.fn(),
    cancel: vi.fn(async () => {}),
    status: vi.fn(async () => ({ online: true, code: null })),
    open: vi.fn(async () => {}),
    remove: vi.fn(async () => {}),
    rename: vi.fn(),
    setRoute: vi.fn(
      async (id: string) => native.current.hosts.find((h) => h.id === id)!
    ),
    scanCode: vi.fn(async (): Promise<string | null> => null),
    cancelScan: vi.fn(async () => {}),
    openSettings: vi.fn(async () => {}),
    pendingImports: vi.fn(async (): Promise<PendingImport[]> => []),
    importPending: vi.fn(
      async (): Promise<ImportResult> => ({ imported: 0, pending: [] })
    ),
    forgetPending: vi.fn(async (): Promise<PendingImport[]> => []),
    allowPlaintextImport: vi.fn(
      async (): Promise<ImportResult> => ({ imported: 0, pending: [] })
    ),
    srnAccount: vi.fn(async (): Promise<SrnUser | null> => null),
    srnSignIn: vi.fn(),
    srnSignOut: vi.fn(async () => {}),
    srnHosts: vi.fn(async (): Promise<SrnHost[]> => []),
    srnPair: vi.fn(),
    srnOpenLinkSettings: vi.fn(async () => {}),
    takeLink: vi.fn(async (): Promise<string | null> => null),
    takePushOpen: vi.fn(async (): Promise<string | null> => null),
  }
  return native
}

function setup(native: Native, search = "") {
  const root = document.createElement("div")
  document.body.replaceChildren(root)
  const replaceUrl = vi.fn()
  const back: { onBack: (() => void) | null; release: () => void } = {
    onBack: null,
    release: vi.fn(),
  }
  const holdBack = vi.fn((onBack: () => void) => {
    back.onBack = onBack
    return back.release
  })
  const launcher = new Launcher(root, native, t, {
    search,
    replaceUrl,
    holdBack,
  })
  return { root, launcher, replaceUrl, back }
}

function button(root: HTMLElement, label: string): HTMLButtonElement {
  const found = [...root.querySelectorAll("button")].find(
    (b) => b.textContent === label
  )
  if (!found) throw new Error(`no button "${label}" in ${root.textContent}`)
  return found
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0))

function rejection(code: string, detail = ""): CommandError {
  return { code, detail }
}

describe("launcher dictionaries", () => {
  const reference = Object.keys(NATIVE_MESSAGES.en).sort()
  const vars = (text: string) =>
    [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort()

  it.each(LOCALES)("%s has exactly the English keys and {vars}", (locale) => {
    expect(Object.keys(NATIVE_MESSAGES[locale]).sort()).toEqual(reference)
    for (const key of reference as NativeKey[]) {
      const text = NATIVE_MESSAGES[locale][key]
      expect(text.trim()).not.toBe("")
      expect(vars(text)).toEqual(vars(NATIVE_MESSAGES.en[key]))
    }
  })

  it("has copy for every error the app reports", () => {
    for (const code of [
      "unreachable",
      "certificate",
      "unauthorized",
      "devices_full",
      "host_too_old",
      "page_timeout",
      "not_codeg",
      "invalid_url",
      "host_offline",
      "revoked",
      "denied",
      "approval_timeout",
      "link_expired",
      "pairing_used",
      "invalid_link",
      "scan_invalid",
      "scan_unrecognized",
      "rate_limited",
      "direct_off",
      "camera_denied",
      "camera_unavailable",
      "local_network",
      "plaintext_not_accepted",
      "over_limit",
      "host_identity",
      "host_outdated",
      "relay_outdated",
      "ticket_refused",
      "srn_unreachable",
      "srn_unexpected",
      "srn_denied",
      "srn_signed_out",
      "srn_links_not_verified",
      "srn_unsupported",
      "srn_host_not_found",
    ]) {
      expect(errorCopy(code).title).not.toBe("error.generic.title")
    }
    expect(errorCopy("storage").title).toBe("error.generic.title")
  })

  it("reads the scanner plugin's rejections", () => {
    expect(scanFailure({ message: "cancelled" })).toBeNull()
    expect(
      scanFailure({
        message: "No camera available on this device (e.g., iOS Simulator)",
      })
    ).toEqual({ code: "camera_unavailable", detail: "" })
    expect(scanFailure({ message: "denied by the user" })).toEqual({
      code: "camera_denied",
      detail: "",
    })
    expect(scanFailure("boom")).toEqual({ code: "internal", detail: "boom" })
  })

  it("tells pairing links from addresses", () => {
    expect(looksLikeLink("https://relay.codeg.app/#pair=abc")).toBe(true)
    expect(looksLikeLink("https://codeg.app/add#d=abc")).toBe(true)
    expect(looksLikeLink("192.168.1.5:3080")).toBe(false)
  })
})

describe("Launcher", () => {
  const names = (root: HTMLElement) =>
    [...root.querySelectorAll(".host-name")].map((n) => n.textContent)

  it.each([
    ["without computers", []],
    ["with computers", [host("a"), host("b")]],
  ])("links the privacy policy %s", async (_, hosts) => {
    const { root, launcher } = setup(fakeNative(state(hosts)))
    await launcher.start()
    const about = root.querySelector(".about")!
    expect(about.textContent).toBe("Codeg 2.0.0 · Privacy policy")
    expect(about.querySelector("a")!.href).toBe(PRIVACY_URL)
  })

  it("opens the computer used last on a cold start, without the list", async () => {
    const native = fakeNative(state([host("a"), host("b")], "b"))
    vi.mocked(native.open).mockReturnValue(new Promise(() => {}))
    const { launcher, replaceUrl, root } = setup(native)
    await launcher.start()
    expect(native.open).toHaveBeenCalledWith("b")
    // Going back from the computer lands on the list.
    expect(replaceUrl).toHaveBeenCalledWith("?from=b")
    // The opening screen, naming it, with the way to the list.
    expect(names(root)).toEqual([])
    expect(root.querySelector(".boot")).not.toBeNull()
    expect(root.textContent).toContain(
      t("opening.connecting", { name: "Mac b" })
    )
    // The computer being opened is not asked separately.
    expect(native.status).toHaveBeenCalledTimes(1)
    expect(native.status).toHaveBeenCalledWith("a")
    button(root, t("error.back")).click()
    expect(native.cancel).toHaveBeenCalled()
    expect(names(root)).toEqual(["Mac a", "Mac b"])
  })

  it("shows how far the computer's page is, on one screen that stays", async () => {
    const native = fakeNative(state([host("a"), host("b")], "b"))
    vi.mocked(native.open).mockReturnValue(new Promise(() => {}))
    const { launcher, root } = setup(native)
    await launcher.start()
    const screen = root.querySelector(".boot")!
    const bar = root.querySelector<HTMLElement>(".boot-progress")!
    expect(bar.hidden).toBe(true)
    launcher.progress({ id: "b", done: 10, total: 40 })
    // The same elements: only the words and the bar change.
    expect(root.querySelector(".boot")).toBe(screen)
    expect(root.querySelector(".boot-text")!.textContent).toBe(
      t("opening.downloading")
    )
    expect(bar.hidden).toBe(false)
    const filled = bar.firstElementChild as HTMLElement
    expect(filled.style.width).toBe("25%")
    launcher.progress({ id: "b", done: 40, total: 40 })
    expect(filled.style.width).toBe("100%")
    // Stopped: what still comes changes nothing.
    button(root, t("error.back")).click()
    launcher.progress({ id: "b", done: 40, total: 40 })
    expect(root.querySelector(".boot")).toBeNull()
  })

  it("leaves the list for the download of a computer opened from it", async () => {
    const native = fakeNative(state([host("a"), host("b")]))
    vi.mocked(native.open).mockReturnValue(new Promise(() => {}))
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    launcher.progress({ id: "b", done: 1, total: 4 })
    expect(root.querySelector(".boot")).toBeNull()
    void launcher.open(host("b"))
    expect(root.querySelector(".boot")).toBeNull()
    launcher.progress({ id: "a", done: 1, total: 4 })
    expect(root.querySelector(".boot")).toBeNull()
    launcher.progress({ id: "b", done: 1, total: 4 })
    expect(root.querySelector(".boot")).not.toBeNull()
  })

  it("ends a cold start's opening on the list, the error on its row", async () => {
    const native = fakeNative(state([host("a"), host("b")], "b"))
    vi.mocked(native.open).mockRejectedValueOnce(rejection("unreachable"))
    const { launcher, root } = setup(native)
    await launcher.start()
    await flush()
    expect(names(root)).toEqual(["Mac a", "Mac b"])
    expect(root.querySelector(".host-error")!.textContent).toContain(
      t("error.unreachable.title", { name: "Mac b" })
    )
  })

  it("shows the list, not the last computer, when its page did not load", async () => {
    // It failed, hung or was left loading: `autoOpen` is not it.
    const native = fakeNative(state([host("a"), host("b")], "b", null))
    const { launcher, root } = setup(native)
    await launcher.start()
    await flush()
    expect(native.open).not.toHaveBeenCalled()
    expect(names(root)).toEqual(["Mac a", "Mac b"])
  })

  it("does not open the only computer again when its page did not load", async () => {
    const native = fakeNative(state([host("a")], "a", null))
    const { launcher, root } = setup(native)
    await launcher.start()
    expect(native.open).not.toHaveBeenCalled()
    expect(names(root)).toEqual(["Mac a"])
  })

  it("tells a page that did not load on its row", async () => {
    const native = fakeNative(state([host("a")], "a", null))
    const { launcher, root } = setup(native, "?from=a&error=page_timeout")
    await launcher.start()
    expect(root.querySelector(".host-error")!.textContent).toContain(
      t("error.pageTimeout.title", { name: "Mac a" })
    )
  })

  it("opens the only computer even if none was opened before", async () => {
    const native = fakeNative(state([host("a")]))
    const { launcher } = setup(native)
    await launcher.start()
    expect(native.open).toHaveBeenCalledWith("a")
  })

  it("shows the list when coming back from a computer", async () => {
    const native = fakeNative(
      state([host("a"), host("b", { plaintext: false })], "a")
    )
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await flush()
    expect(native.open).not.toHaveBeenCalled()
    expect(names(root)).toEqual(["Mac a", "Mac b"])
    expect(root.querySelectorAll(".badge:not(.badge-quiet)")).toHaveLength(1)
    expect(root.querySelector(".badge-quiet")!.textContent).toBe(
      t("list.lastUsed")
    )
    expect(root.querySelectorAll(".status-online")).toHaveLength(2)
  })

  it("marks the computers that do not answer", async () => {
    const native = fakeNative(state([host("a"), host("b")]))
    vi.mocked(native.status).mockImplementation(async (id) =>
      id === "a"
        ? { online: true, code: null }
        : { online: false, code: "unreachable" }
    )
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await flush()
    const dots = [...root.querySelectorAll(".status-dot")].map(
      (d) => d.className
    )
    expect(dots).toEqual([
      "status-dot status-online",
      "status-dot status-offline",
    ])
  })

  it("shows the error the computer's page came back with on its row", async () => {
    const native = fakeNative(state([host("a"), host("b")]))
    const { launcher, root } = setup(native, "?from=b&error=unreachable")
    await launcher.start()
    const error = root.querySelector(".host-error")!
    expect(error.closest(".host")!.textContent).toContain("Mac b")
    expect(error.textContent).toContain(
      t("error.unreachable.title", { name: "Mac b" })
    )
  })

  it("stops opening a computer on cancel", async () => {
    const native = fakeNative(state([host("a")], "a"))
    let reject: (err: unknown) => void = () => {}
    vi.mocked(native.open).mockReturnValueOnce(
      new Promise((_, r) => {
        reject = r
      })
    )
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    root.querySelector<HTMLButtonElement>(".host-open")!.click()
    button(root, t("list.cancel")).click()
    expect(native.cancel).toHaveBeenCalled()
    expect(root.querySelector(".host-busy")).toBeNull()
    reject(rejection("cancelled"))
    await flush()
    expect(root.querySelector(".host-error")).toBeNull()
  })

  it("keeps what was typed when adding fails", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.addDirect).mockRejectedValueOnce(rejection("unauthorized"))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addManual")).click()
    const inputs = root.querySelectorAll("input")
    inputs[0].value = "https://codeg.example.com"
    inputs[1].value = "wrong"
    root.querySelector("form")!.requestSubmit()
    await flush()
    const again = root.querySelectorAll("input")
    expect(again[0].value).toBe("https://codeg.example.com")
    expect(again[1].value).toBe("wrong")
    expect(root.querySelector("[role=alert]")!.textContent).toContain(
      t("error.unauthorized.title", { name: "https://codeg.example.com" })
    )
  })

  it("asks before keeping a plain http computer", async () => {
    const native = fakeNative(state([]))
    const added = host("new")
    vi.mocked(native.addDirect)
      .mockRejectedValueOnce(rejection("plaintext_not_accepted"))
      .mockImplementationOnce(async () => {
        native.current = state([added])
        return added
      })
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addManual")).click()
    const inputs = root.querySelectorAll("input")
    inputs[0].value = "10.0.0.2:3080"
    inputs[1].value = "secret"
    root.querySelector("form")!.requestSubmit()
    await flush()
    expect(native.addDirect).toHaveBeenLastCalledWith({
      address: "10.0.0.2:3080",
      token: "secret",
      name: null,
      acceptPlaintext: false,
    })
    expect(root.textContent).toContain(t("plaintext.title"))
    button(root, t("plaintext.accept")).click()
    await flush()
    expect(native.addDirect).toHaveBeenLastCalledWith(
      expect.objectContaining({ acceptPlaintext: true })
    )
    expect(native.open).toHaveBeenCalledWith("new")
  })

  it("offers adding by address only where there is no camera", async () => {
    const native = fakeNative({ ...state([]), platform: "macos" })
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.add"))
    expect(root.textContent).not.toContain(t("list.scan"))
  })

  it("adds a relay computer by its scanned code", async () => {
    const native = fakeNative(state([]))
    const added = host("r", { route: "relay", address: null })
    vi.mocked(native.scanCode).mockResolvedValueOnce("https://x/#pair=abc")
    vi.mocked(native.scan).mockResolvedValueOnce({
      kind: "relay",
      hostName: "Studio",
      sas: "482913",
    } satisfies ScanView)
    let approve: (host: HostView) => void = () => {}
    vi.mocked(native.pair).mockReturnValueOnce(
      new Promise((resolve) => {
        approve = resolve
      })
    )
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    expect(native.scan).toHaveBeenCalledWith("https://x/#pair=abc")
    expect(root.querySelector(".sas")!.textContent).toBe("482913")
    expect(native.pair).toHaveBeenCalledWith(false)
    native.current = state([added])
    approve(added)
    await flush()
    expect(native.open).toHaveBeenCalledWith("r")
    expect(root.textContent).toContain(t("list.relay"))
  })

  it("adds a direct computer from a pasted invitation, asking about http", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.scan).mockResolvedValueOnce({
      kind: "direct",
      hostName: "Studio",
      address: "http://10.0.0.9:3080",
      plaintext: true,
    } satisfies ScanView)
    vi.mocked(native.pair).mockReturnValueOnce(new Promise(() => {}))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addManual")).click()
    root.querySelectorAll("input")[0].value = "https://codeg.app/add#d=abc"
    root.querySelector("form")!.requestSubmit()
    await flush()
    expect(native.scan).toHaveBeenCalledWith("https://codeg.app/add#d=abc")
    expect(native.addDirect).not.toHaveBeenCalled()
    expect(root.textContent).toContain(t("plaintext.title"))
    button(root, t("plaintext.accept")).click()
    await flush()
    expect(native.pair).toHaveBeenCalledWith(true)
    expect(root.textContent).toContain(t("approve.title"))
    button(root, t("list.cancel")).click()
    expect(native.cancel).toHaveBeenCalled()
  })

  it("does not open a computer added just before a cancel", async () => {
    const native = fakeNative(state([]))
    const added = host("new")
    vi.mocked(native.addDirect).mockResolvedValueOnce(added)
    const { launcher, root } = setup(native)
    await launcher.start()
    // The list is still being read when the user cancels.
    let listed: (s: LauncherState) => void = () => {}
    vi.mocked(native.state).mockReturnValueOnce(
      new Promise((resolve) => {
        listed = resolve
      })
    )
    button(root, t("list.addManual")).click()
    const inputs = root.querySelectorAll("input")
    inputs[0].value = "https://codeg.example.com"
    inputs[1].value = "secret"
    root.querySelector("form")!.requestSubmit()
    await flush()
    button(root, t("list.cancel")).click()
    listed(state([added]))
    await flush()
    expect(native.open).not.toHaveBeenCalled()
  })

  it("sends a phone without camera access to the settings", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.scanCode).mockRejectedValueOnce(rejection("camera_denied"))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    expect(root.textContent).toContain(t("error.cameraDenied.title"))
    button(root, t("error.openSettings")).click()
    expect(native.openSettings).toHaveBeenCalled()
  })

  it("says why a computer could not be opened and offers to try again", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.open)
      .mockRejectedValueOnce(rejection("unauthorized", "401"))
      .mockResolvedValueOnce(undefined)
    const { launcher, root } = setup(native)
    await launcher.start()
    await flush()
    expect(root.querySelector(".host-error")!.textContent).toContain(
      t("error.unauthorized.title", { name: "Mac a" })
    )
    // A phone the computer no longer accepts can be removed from here.
    button(root, t("error.remove"))
    button(root, t("error.retry")).click()
    await flush()
    expect(native.open).toHaveBeenCalledTimes(2)
  })

  it("removes a computer after confirming", async () => {
    const native = fakeNative(state([host("a"), host("b")]))
    vi.mocked(native.remove).mockImplementationOnce(async () => {
      native.current = state([host("b")])
    })
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    root.querySelector<HTMLButtonElement>(".host-more")!.click()
    button(root, t("list.remove")).click()
    expect(root.textContent).toContain(t("remove.title", { name: "Mac a" }))
    button(root, t("remove.confirm")).click()
    await flush()
    expect(native.remove).toHaveBeenCalledWith("a")
    expect(names(root)).toEqual(["Mac b"])
  })
})

describe("Launcher scanning", () => {
  /** Starts a scan from the empty list; the camera answers `answer`. */
  async function scanning(answer: Promise<string | null>) {
    const native = fakeNative(state([]))
    vi.mocked(native.scanCode).mockReturnValue(answer)
    const view = setup(native)
    await view.launcher.start()
    button(view.root, t("list.scan")).click()
    await flush()
    return { native, ...view }
  }

  it("shows the camera through the page, with a way out", async () => {
    let answer: (text: string | null) => void = () => {}
    const { native, root, back } = await scanning(
      new Promise((resolve) => (answer = resolve))
    )
    expect(document.documentElement.classList.contains("scanning")).toBe(true)
    expect(root.querySelector(".scan-frame")).not.toBeNull()
    expect(root.textContent).toContain(t("scan.hint"))
    button(root, t("list.cancel")).click()
    expect(native.cancelScan).toHaveBeenCalledTimes(1)
    // The plugin answers a cancelled scan with nothing.
    answer(null)
    await flush()
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
    expect(back.release).toHaveBeenCalledTimes(1)
    expect(root.textContent).toContain(t("list.scan"))
  })

  it("cancels on the system's back", async () => {
    const { native, back } = await scanning(new Promise(() => {}))
    expect(back.onBack).not.toBeNull()
    back.onBack!()
    expect(native.cancelScan).toHaveBeenCalledTimes(1)
  })

  /** The Android plugin never answers a cancelled scan. */
  it("leaves the camera on cancel without waiting for the plugin", async () => {
    const { root, back } = await scanning(new Promise(() => {}))
    button(root, t("list.cancel")).click()
    await flush()
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
    expect(back.release).toHaveBeenCalledTimes(1)
    expect(root.textContent).toContain(t("list.scan"))
  })

  it("goes on with what it read", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.scanCode).mockResolvedValue("https://codeg.app/add#d=x")
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher, root, back } = setup(native)
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    expect(native.scan).toHaveBeenCalledWith("https://codeg.app/add#d=x")
    expect(back.release).toHaveBeenCalledTimes(1)
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
  })

  it("says when there is no camera to scan with", async () => {
    const { root } = await scanning(
      Promise.reject({ code: "camera_unavailable", detail: "" })
    )
    expect(root.textContent).toContain(t("error.cameraUnavailable.title"))
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
  })
})

describe("Launcher and links that open the app", () => {
  const invite = "https://codeg.app/add#d=abc"

  it("adds the computer of the link it was opened with, opening none", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.takeLink).mockResolvedValueOnce(invite)
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher, root } = setup(native)
    await launcher.start()
    expect(native.scan).toHaveBeenCalledWith(invite)
    expect(native.open).not.toHaveBeenCalled()
    expect(root.textContent).toContain(t("scan.busy"))
  })

  it("takes a link that comes while it starts once it has started", async () => {
    const native = fakeNative(state([host("a")], "a"))
    let listed: (s: LauncherState) => void = () => {}
    vi.mocked(native.state).mockReturnValueOnce(
      new Promise((resolve) => {
        listed = resolve
      })
    )
    vi.mocked(native.takeLink)
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce(invite)
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher } = setup(native)
    const started = launcher.start()
    // The nudge comes before the start has read the list.
    await launcher.takeLink()
    expect(native.takeLink).not.toHaveBeenCalled()
    listed(state([host("a")], "a"))
    await started
    expect(native.takeLink).toHaveBeenCalledTimes(2)
    expect(native.scan).toHaveBeenCalledWith(invite)
    expect(native.open).not.toHaveBeenCalled()
  })

  it("leaves the camera for a link that comes while scanning", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.scanCode).mockReturnValue(new Promise(() => {}))
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher, root, back } = setup(native)
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    vi.mocked(native.takeLink).mockResolvedValueOnce(invite)
    await launcher.takeLink()
    await flush()
    expect(native.cancelScan).toHaveBeenCalledTimes(1)
    expect(back.release).toHaveBeenCalledTimes(1)
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
    expect(native.scan).toHaveBeenCalledWith(invite)
    expect(root.textContent).toContain(t("scan.busy"))
  })

  it("takes over from a computer being opened", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.open).mockReturnValue(new Promise(() => {}))
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher, root } = setup(native)
    await launcher.start()
    expect(native.open).toHaveBeenCalledWith("a")
    vi.mocked(native.takeLink).mockResolvedValueOnce(invite)
    await launcher.takeLink()
    expect(native.scan).toHaveBeenCalledWith(invite)
    // Cancelled, the list no longer shows it being opened.
    button(root, t("list.cancel")).click()
    await flush()
    expect(root.querySelector(".host-busy")).toBeNull()
  })

  it("does nothing when no link waits", async () => {
    const native = fakeNative(state([host("a")]))
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await launcher.takeLink()
    expect(native.scan).not.toHaveBeenCalled()
    expect(root.querySelector(".host-name")!.textContent).toBe("Mac a")
  })
})

describe("Launcher and tapped notifications", () => {
  it("opens the tapped notification's computer instead of the last one", async () => {
    const native = fakeNative(state([host("a"), host("b")], "a"))
    vi.mocked(native.takePushOpen).mockResolvedValueOnce("b")
    const { launcher, replaceUrl } = setup(native, "?from=push")
    await launcher.start()
    expect(native.open).toHaveBeenCalledTimes(1)
    expect(native.open).toHaveBeenCalledWith("b")
    expect(replaceUrl).toHaveBeenCalledWith("?from=b")
    expect(native.status).not.toHaveBeenCalledWith("b")
  })

  it("lets a waiting pairing link go first", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.takeLink).mockResolvedValueOnce(
      "https://codeg.app/add#d=abc"
    )
    vi.mocked(native.takePushOpen).mockResolvedValue("a")
    vi.mocked(native.scan).mockReturnValue(new Promise(() => {}))
    const { launcher } = setup(native)
    await launcher.start()
    expect(native.takePushOpen).not.toHaveBeenCalled()
    expect(native.open).not.toHaveBeenCalled()
  })

  it("opens none when the tapped computer is gone", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.takePushOpen).mockResolvedValueOnce("gone")
    const { launcher, root } = setup(native, "?from=push")
    await launcher.start()
    expect(native.open).not.toHaveBeenCalled()
    expect(root.querySelector(".host-name")!.textContent).toBe("Mac a")
  })

  it("takes a tap that comes while it starts once it has started", async () => {
    const native = fakeNative(state([host("a"), host("b")], "a"))
    let listed: (s: LauncherState) => void = () => {}
    vi.mocked(native.state).mockReturnValueOnce(
      new Promise((resolve) => {
        listed = resolve
      })
    )
    vi.mocked(native.takePushOpen)
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce("b")
    const { launcher } = setup(native, "?from=a")
    const started = launcher.start()
    await launcher.takePushOpen()
    expect(native.takePushOpen).not.toHaveBeenCalled()
    listed(state([host("a"), host("b")], "a"))
    await started
    expect(native.takePushOpen).toHaveBeenCalledTimes(2)
    expect(native.open).toHaveBeenCalledWith("b")
  })

  it("leaves the camera for a tap that comes while scanning", async () => {
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.scanCode).mockReturnValue(new Promise(() => {}))
    const { launcher, root, back } = setup(native, "?from=a")
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    vi.mocked(native.takePushOpen).mockResolvedValueOnce("a")
    await launcher.takePushOpen()
    await flush()
    expect(native.cancelScan).toHaveBeenCalledTimes(1)
    expect(back.release).toHaveBeenCalledTimes(1)
    expect(document.documentElement.classList.contains("scanning")).toBe(false)
    expect(native.open).toHaveBeenCalledWith("a")
    expect(root.querySelector(".boot")).not.toBeNull()
  })

  it("opens the tapped computer when the page comes back from history", async () => {
    const native = fakeNative(state([host("a"), host("b")]))
    const { launcher } = setup(native, "?from=a")
    await launcher.start()
    expect(native.open).not.toHaveBeenCalled()
    vi.mocked(native.takePushOpen).mockResolvedValueOnce("b")
    await launcher.resume()
    expect(native.open).toHaveBeenCalledWith("b")
  })
})

describe("Launcher row errors", () => {
  it("says what to check for a computer reached through a relay", async () => {
    const native = fakeNative(
      state([host("a", { route: "relay", address: null, plaintext: false })])
    )
    const { launcher, root } = setup(native, "?from=a&error=unreachable")
    await launcher.start()
    const error = root.querySelector(".host-error")!
    expect(error.textContent).toContain(t("error.unreachableRelay.body"))
    expect(error.textContent).not.toContain(t("error.unreachable.body"))
  })
})

describe("Launcher and the local network", () => {
  it("sends a phone kept off the local network to the settings", async () => {
    const native = fakeNative(state([host("a")], "a"))
    vi.mocked(native.open).mockRejectedValueOnce(
      rejection("local_network", "EHOSTUNREACH")
    )
    const { launcher, root } = setup(native)
    await launcher.start()
    await flush()
    const error = root.querySelector(".host-error")!
    expect(error.textContent).toContain(t("error.localNetwork.title"))
    expect(error.textContent).toContain(t("error.localNetwork.body"))
    button(root, t("error.openSettings")).click()
    expect(native.openSettings).toHaveBeenCalled()
    // Allowed meanwhile: trying again opens it.
    button(root, t("error.retry")).click()
    await flush()
    expect(native.open).toHaveBeenCalledTimes(2)
  })

  it("names the permission Android has for it", async () => {
    const native = fakeNative({
      ...state([host("a")], "a"),
      platform: "android",
    })
    vi.mocked(native.open).mockRejectedValueOnce(rejection("local_network"))
    const { launcher, root } = setup(native)
    await launcher.start()
    await flush()
    const error = root.querySelector(".host-error")!
    expect(error.textContent).toContain(t("error.localNetwork.bodyAndroid"))
    expect(error.textContent).not.toContain(t("error.localNetwork.body"))
    button(root, t("error.openSettings")).click()
    expect(native.openSettings).toHaveBeenCalled()
  })

  it("offers the settings when adding a computer on the LAN fails so", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.scanCode).mockResolvedValue("https://codeg.app/add#d=x")
    vi.mocked(native.scan).mockRejectedValueOnce(rejection("local_network"))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.scan")).click()
    await flush()
    await flush()
    expect(root.textContent).toContain(t("error.localNetwork.title"))
    button(root, t("error.openSettings")).click()
    expect(native.openSettings).toHaveBeenCalled()
  })
})

describe("Launcher and the previous app's computers", () => {
  function pending(id: string, extra: Partial<PendingImport> = {}) {
    return {
      id,
      name: `Old ${id}`,
      address: `https://${id}.example.com`,
      plaintext: false,
      needsConsent: false,
      failed: null,
      lastError: null,
      ...extra,
    } satisfies PendingImport
  }

  it("lists them until they are added, then the computers", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.pendingImports).mockResolvedValue([pending("x")])
    let finish: (result: ImportResult) => void = () => {}
    vi.mocked(native.importPending).mockReturnValue(
      new Promise((resolve) => (finish = resolve))
    )
    const { launcher, root } = setup(native)
    await launcher.start()
    // Not the empty screen: the computer is on its way.
    expect(root.textContent).not.toContain(t("list.empty.title"))
    expect(root.textContent).toContain(t("import.title"))
    expect(root.textContent).toContain("Old x")
    expect(root.textContent).toContain(t("import.adding"))
    expect(native.importPending).toHaveBeenCalledTimes(1)
    native.current = state([host("a", { name: "Old x" })])
    finish({ imported: 1, pending: [] })
    await flush()
    await flush()
    expect(root.textContent).not.toContain(t("import.title"))
    expect(
      [...root.querySelectorAll(".host-name")].map((n) => n.textContent)
    ).toEqual(["Old x"])
    // Its dot is checked like the others'.
    expect(native.status).toHaveBeenCalledWith("a")
  })

  it("keeps one that cannot be reached for the next time", async () => {
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([pending("x")])
    vi.mocked(native.importPending).mockResolvedValue({
      imported: 0,
      pending: [pending("x")],
    })
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await flush()
    expect(root.textContent).toContain(t("import.waiting"))
    await launcher.resume()
    await flush()
    expect(native.importPending).toHaveBeenCalledTimes(2)
  })

  it("says why one will not be added, and does not try it again", async () => {
    const failed = pending("x", { failed: "unauthorized" })
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([failed])
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    expect(root.querySelector(".pending-failed")!.textContent).toBe(
      t("error.unauthorized.title", { name: "Old x" })
    )
    expect(native.importPending).not.toHaveBeenCalled()
    button(root, t("import.forget")).click()
    await flush()
    expect(native.forgetPending).toHaveBeenCalledWith("x")
    expect(root.textContent).not.toContain(t("import.title"))
  })

  it("asks before a plain http one is contacted", async () => {
    const plain = pending("x", {
      address: "http://192.168.1.20:3080",
      plaintext: true,
      needsConsent: true,
    })
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([plain])
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await flush()
    // Nothing to add without the user's word.
    expect(native.importPending).not.toHaveBeenCalled()
    expect(root.querySelector(".pending-status")!.textContent).toBe(
      t("plaintext.title")
    )
    button(root, t("plaintext.accept")).click()
    // The warning every http:// address gets.
    expect(root.textContent).toContain(t("plaintext.body"))
    expect(native.allowPlaintextImport).not.toHaveBeenCalled()
    let finish: (result: ImportResult) => void = () => {}
    vi.mocked(native.allowPlaintextImport).mockReturnValue(
      new Promise((resolve) => (finish = resolve))
    )
    button(root, t("plaintext.accept")).click()
    expect(native.allowPlaintextImport).toHaveBeenCalledWith("x")
    expect(root.textContent).toContain(t("import.adding"))
    native.current = state([host("a"), host("b", { name: "Old x" })])
    finish({ imported: 1, pending: [] })
    await flush()
    await flush()
    expect(root.textContent).not.toContain(t("import.title"))
    expect(native.importPending).not.toHaveBeenCalled()
  })

  it("going back from the warning leaves it waiting", async () => {
    const plain = pending("x", { plaintext: true, needsConsent: true })
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([plain])
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    button(root, t("plaintext.accept")).click()
    button(root, t("plaintext.back")).click()
    expect(native.allowPlaintextImport).not.toHaveBeenCalled()
    expect(root.textContent).toContain(t("import.title"))
  })

  it("cannot forget one while it is being added", async () => {
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([pending("x")])
    let finish: (result: ImportResult) => void = () => {}
    vi.mocked(native.importPending).mockReturnValue(
      new Promise((resolve) => (finish = resolve))
    )
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    const forget = button(root, t("import.forget"))
    expect(forget.disabled).toBe(true)
    forget.click()
    await flush()
    expect(native.forgetPending).not.toHaveBeenCalled()
    finish({ imported: 0, pending: [pending("x")] })
    await flush()
    await flush()
    const after = button(root, t("import.forget"))
    expect(after.disabled).toBe(false)
    after.click()
    await flush()
    expect(native.forgetPending).toHaveBeenCalledWith("x")
  })

  it("points to Settings when the local network is refused", async () => {
    const refused = pending("x", { lastError: "local_network" })
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([refused])
    vi.mocked(native.importPending).mockResolvedValue({
      imported: 0,
      pending: [refused],
    })
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    await flush()
    await flush()
    expect(root.querySelector(".pending-status")!.textContent).toBe(
      t("error.localNetwork.title")
    )
    button(root, t("error.openSettings")).click()
    expect(native.openSettings).toHaveBeenCalled()
  })

  it("says so when an import added it before it was forgotten", async () => {
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([
      pending("x", { failed: "devices_full" }),
    ])
    vi.mocked(native.forgetPending).mockRejectedValue(
      rejection("already_added")
    )
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    native.current = state([host("a"), host("b", { name: "Old x" })])
    button(root, t("import.forget")).click()
    await flush()
    expect(root.textContent).toContain(t("error.alreadyAdded.title"))
    button(root, t("error.back")).click()
    await flush()
    await flush()
    expect(root.textContent).not.toContain(t("import.title"))
    expect(
      [...root.querySelectorAll(".host-name")].map((n) => n.textContent)
    ).toContain("Old x")
  })

  it("says when the previous app kept no token", async () => {
    const lost = pending("x", { failed: "no_token" })
    const native = fakeNative(state([host("a")]))
    vi.mocked(native.pendingImports).mockResolvedValue([lost])
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    expect(root.querySelector(".pending-failed")!.textContent).toBe(
      t("error.noToken.title", { name: "Old x" })
    )
  })
})

describe("WebView floor", () => {
  const OLD =
    "Mozilla/5.0 (Linux; Android 11; Pixel 3 Build/RQ3A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/83.0.4103.106 Mobile Safari/537.36"
  const NEW = OLD.replace("Chrome/83.0.4103.106", "Chrome/131.0.6778.39")

  it("reads the Chromium version of the user agent", () => {
    expect(chromiumMajor(OLD)).toBe(83)
    expect(chromiumMajor(NEW)).toBe(131)
    expect(chromiumMajor("Mozilla/5.0 (iPhone) AppleWebKit/605.1.15")).toBe(
      null
    )
  })

  it("stops an Android WebView older than Tailwind v4's floor only", () => {
    expect(outdatedWebView("android", OLD)).toBe(83)
    expect(outdatedWebView("android", NEW)).toBeNull()
    const floor = OLD.replace("Chrome/83.", `Chrome/${MIN_CHROMIUM}.`)
    expect(outdatedWebView("android", floor)).toBeNull()
    // iOS has WebKit; a desktop build is not checked.
    expect(outdatedWebView("ios", OLD)).toBeNull()
    expect(outdatedWebView(undefined, OLD)).toBeNull()
  })

  it("asks to update it on Google Play", () => {
    const root = document.createElement("div")
    root.textContent = "spinner"
    renderWebViewGate(root, t, 83)
    expect(root.textContent).toContain(t("webview.title"))
    expect(root.textContent).toContain(
      t("webview.body", { version: "83", required: String(MIN_CHROMIUM) })
    )
    expect(root.textContent).not.toContain("spinner")
    const link = root.querySelector("a")!
    expect(link.textContent).toBe(t("webview.update"))
    expect(link.getAttribute("href")).toBe(WEBVIEW_STORE_URL)
  })
})

describe("Launcher with both routes", () => {
  const both = (extra: Partial<HostView> = {}) =>
    host("a", { route: "both", ...extra })

  it("shows a computer reached both ways once, with both", async () => {
    const native = fakeNative(state([both()]))
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    const row = root.querySelector(".host")!
    expect(row.textContent).toContain("http://10.0.0.1:3080")
    expect(row.querySelector(".badge-route")!.textContent).toBe(
      t("list.routeBoth")
    )
  })

  it("picks the route from the row's menu", async () => {
    const native = fakeNative(state([both()]))
    vi.mocked(native.setRoute).mockImplementationOnce(async () => {
      native.current = state([both({ preferred: "relay" })])
      return native.current.hosts[0]
    })
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    root.querySelector<HTMLButtonElement>(".host-more")!.click()
    expect(root.textContent).toContain(t("list.connectVia"))
    expect(button(root, t("list.routeAuto")).getAttribute("aria-pressed")).toBe(
      "true"
    )
    button(root, t("list.routeRelay")).click()
    await flush()
    expect(native.setRoute).toHaveBeenCalledWith("a", "relay", false)
    expect(root.querySelector(".badge-route")!.textContent).toBe(
      t("list.routeRelayOnly")
    )
    // Checked again by the route it now opens by.
    expect(native.status).toHaveBeenCalledTimes(2)
  })

  it("asks before using a plain http LAN address the app added", async () => {
    const native = fakeNative(state([both({ plaintextAccepted: false })]))
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    root.querySelector<HTMLButtonElement>(".host-more")!.click()
    button(root, t("list.routeLan")).click()
    expect(native.setRoute).not.toHaveBeenCalled()
    expect(root.textContent).toContain(t("plaintext.title"))
    button(root, t("plaintext.accept")).click()
    await flush()
    expect(native.setRoute).toHaveBeenCalledWith("a", "direct", true)
  })

  it("offers no route choice for a computer with one route", async () => {
    const native = fakeNative(state([host("a")]))
    const { launcher, root } = setup(native, "?from=a")
    await launcher.start()
    root.querySelector<HTMLButtonElement>(".host-more")!.click()
    expect(root.textContent).not.toContain(t("list.connectVia"))
    expect(root.querySelector(".badge-route")).toBeNull()
  })

  it("says what to check when neither route answers", async () => {
    const native = fakeNative(state([both()]))
    const { launcher, root } = setup(native, "?from=a&error=unreachable")
    await launcher.start()
    expect(root.querySelector(".host-error")!.textContent).toContain(
      t("error.unreachableBoth.body")
    )
  })

  it("lets the user agree to plain http when it is the only way left", async () => {
    const native = fakeNative(state([host("a", { plaintextAccepted: false })]))
    const { launcher, root } = setup(
      native,
      "?from=a&error=plaintext_not_accepted"
    )
    await launcher.start()
    button(root, t("plaintext.accept")).click()
    expect(root.textContent).toContain(t("plaintext.title"))
    button(root, t("plaintext.accept")).click()
    await flush()
    expect(native.setRoute).toHaveBeenCalledWith("a", "direct", true)
  })
})

describe("Launcher and SpaceRing", () => {
  const user: SrnUser = { srn: "100042", name: "Ada" }

  function srnHost(hostId: string, extra: Partial<SrnHost> = {}): SrnHost {
    return {
      hostId,
      name: `Studio ${hostId}`,
      region: "Japan",
      offline: false,
      added: null,
      canPair: true,
      ...extra,
    }
  }

  /** The list of the account's computers, signed in already. */
  async function accountList(hosts: SrnHost[], computers: HostView[] = []) {
    const native = fakeNative(state(computers))
    vi.mocked(native.srnAccount).mockResolvedValue(user)
    vi.mocked(native.srnHosts).mockResolvedValue(hosts)
    const view = setup(native, "?from=x")
    await view.launcher.start()
    button(view.root, t("list.addSrn")).click()
    await flush()
    return { native, ...view }
  }

  const rows = (root: HTMLElement) => [
    ...root.querySelectorAll<HTMLButtonElement>(".host-open"),
  ]

  it("signs in in the browser, then lists the account's computers", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.srnSignIn).mockResolvedValueOnce(user)
    vi.mocked(native.srnHosts).mockResolvedValueOnce([srnHost("a")])
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addSrn")).click()
    await flush()
    expect(root.textContent).toContain(t("srn.signIn.body"))
    button(root, t("srn.signIn.button")).click()
    await flush()
    expect(native.srnSignIn).toHaveBeenCalledTimes(1)
    expect(native.srnHosts).toHaveBeenCalledWith("en")
    expect(root.querySelector(".srn-account-name")!.textContent).toBe("Ada")
    expect(root.querySelector(".srn-account-number")!.textContent).toBe(
      t("srn.account", { srn: "100042" })
    )
    expect(root.querySelector(".srn-region")!.textContent).toBe("Japan")
  })

  it("comes back to signing in when the browser was closed", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.srnSignIn).mockRejectedValueOnce(rejection("cancelled"))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addSrn")).click()
    await flush()
    button(root, t("srn.signIn.button")).click()
    await flush()
    button(root, t("srn.signIn.button"))
    expect(native.srnHosts).not.toHaveBeenCalled()
  })

  it("shows Android where to let codeg.app links into the app", async () => {
    const native = fakeNative({ ...state([]), platform: "android" })
    vi.mocked(native.srnSignIn)
      .mockRejectedValueOnce(rejection("srn_links_not_verified"))
      .mockReturnValueOnce(new Promise(() => {}))
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addSrn")).click()
    await flush()
    button(root, t("srn.signIn.button")).click()
    await flush()
    expect(root.textContent).toContain(t("srn.links.title"))
    expect(root.textContent).toContain(t("srn.links.step2"))
    button(root, t("srn.links.open")).click()
    expect(native.srnOpenLinkSettings).toHaveBeenCalledTimes(1)
    button(root, t("srn.links.retry")).click()
    expect(native.srnSignIn).toHaveBeenCalledTimes(2)
  })

  it("lists what can be added, what was, and what needs an update", async () => {
    const { root } = await accountList([
      srnHost("a"),
      srnHost("b", { added: "rec-b" }),
      srnHost("c", { canPair: false, region: null }),
      srnHost("d", { offline: true }),
    ])
    expect(root.textContent).toContain(t("srn.title"))
    const [a, b, c, d] = rows(root)
    expect(a.disabled).toBe(false)
    expect(a.querySelector(".badge")).toBeNull()
    expect(b.querySelector(".badge")!.textContent).toBe(t("srn.added"))
    expect(c.disabled).toBe(true)
    expect(c.textContent).toContain(t("srn.outdated"))
    expect(c.querySelector(".srn-region")).toBeNull()
    expect(d.querySelector(".badge")!.textContent).toBe(t("srn.offline"))
  })

  it("adds one with a tap and opens it once the computer allows", async () => {
    const { native, root } = await accountList([srnHost("a")])
    vi.mocked(native.srnPair).mockResolvedValueOnce({ hostName: "Studio" })
    let approve: (host: HostView) => void = () => {}
    vi.mocked(native.pair).mockReturnValueOnce(
      new Promise((resolve) => {
        approve = resolve
      })
    )
    rows(root)[0].click()
    await flush()
    expect(native.srnPair).toHaveBeenCalledWith("a")
    expect(root.textContent).toContain(
      t("srn.approve.title", { name: "Studio" })
    )
    // No code to compare: the computer knows the request is its account's.
    expect(root.querySelector(".sas")).toBeNull()
    expect(native.pair).toHaveBeenCalledWith(false)
    const added = host("r", { route: "relay", address: null })
    native.current = state([added])
    approve(added)
    await flush()
    expect(native.open).toHaveBeenCalledWith("r")
  })

  it("opens a computer that was added already", async () => {
    const { native, root } = await accountList(
      [srnHost("a", { added: "rec-a" })],
      [host("rec-a")]
    )
    rows(root)[0].click()
    await flush()
    expect(native.srnPair).not.toHaveBeenCalled()
    expect(native.open).toHaveBeenCalledWith("rec-a")
  })

  it("stops waiting for the computer on cancel", async () => {
    const { native, root } = await accountList([srnHost("a")])
    vi.mocked(native.srnPair).mockResolvedValueOnce({ hostName: "Studio" })
    vi.mocked(native.pair).mockReturnValueOnce(new Promise(() => {}))
    rows(root)[0].click()
    await flush()
    button(root, t("list.cancel")).click()
    expect(native.cancel).toHaveBeenCalled()
  })

  it("says what went wrong and tries again from the list", async () => {
    const { native, root } = await accountList([srnHost("a")])
    vi.mocked(native.srnPair).mockRejectedValueOnce(rejection("relay_outdated"))
    rows(root)[0].click()
    await flush()
    expect(root.textContent).toContain(t("error.relayOutdated.title"))
    button(root, t("error.retry")).click()
    await flush()
    expect(native.srnAccount).toHaveBeenCalledTimes(2)
    expect(rows(root)).toHaveLength(1)
  })

  it("names the computer that did not answer in time", async () => {
    const { native, root } = await accountList([srnHost("a")])
    vi.mocked(native.srnPair).mockResolvedValueOnce({ hostName: "Studio" })
    vi.mocked(native.pair).mockRejectedValueOnce(
      rejection("denied", "the pairing was denied (timeout)")
    )
    rows(root)[0].click()
    await flush()
    expect(root.textContent).toContain(t("error.approvalTimeout.title"))
    expect(root.textContent).toContain(t("srn.error.timeout.body"))
    expect(root.textContent).not.toContain(t("error.scanAgain"))
  })

  it("signs in again when SpaceRing no longer takes the phone's token", async () => {
    const native = fakeNative(state([]))
    vi.mocked(native.srnAccount).mockResolvedValueOnce(user)
    vi.mocked(native.srnHosts).mockRejectedValueOnce(
      rejection("srn_signed_out")
    )
    const { launcher, root } = setup(native)
    await launcher.start()
    button(root, t("list.addSrn")).click()
    await flush()
    button(root, t("srn.signIn.button"))
  })

  it("signs out", async () => {
    const { native, root } = await accountList([srnHost("a")])
    button(root, t("srn.signOut")).click()
    await flush()
    expect(native.srnSignOut).toHaveBeenCalledTimes(1)
    button(root, t("srn.signIn.button"))
  })

  it("is offered only on a phone", async () => {
    const native = fakeNative({ ...state([]), platform: "macos" })
    const { launcher, root } = setup(native)
    await launcher.start()
    expect(root.textContent).not.toContain(t("list.addSrn"))
  })
})
