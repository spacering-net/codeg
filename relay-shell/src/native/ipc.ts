/**
 * The launcher's calls into the app (`src-tauri/apps/codeg-mobile/src/
 * commands.rs`). Only the launcher has IPC: the computers' pages are remote
 * origins without any. Errors come back as `{ code, detail }`: `code` picks
 * the message the launcher shows.
 */
import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"

/** Which route opens a computer that has both. */
export type RoutePreference = "auto" | "direct" | "relay"

export interface HostView {
  id: string
  name: string
  /** How the app reaches it: directly (LAN), through a relay, or both. */
  route: "direct" | "relay" | "both"
  /** Which route opens it when it has both. */
  preferred: RoutePreference
  /** The direct address, for the list's second line. */
  address: string | null
  /** The direct route is plain `http://`. */
  plaintext: boolean
  /**
   * The user agreed to that plain `http://` (false for one the app added
   * by itself, until the user chooses it).
   */
  plaintextAccepted: boolean
  lastOpenedAt: number | null
  createdAt: number
  hostVersion: string | null
}

export interface LauncherState {
  /** Most recently used first. */
  hosts: HostView[]
  lastOpened: string | null
  /**
   * The computer a cold start opens: the last one, if its page loaded
   * then (one that failed, hung or was left loading is not opened again).
   */
  autoOpen: string | null
  version: string
  platform: string
}

export interface CommandError {
  code: string
  detail: string
}

export interface AddDirect {
  address: string
  token: string
  name: string | null
  acceptPlaintext: boolean
}

/** What a scanned code (or a pasted link) turned out to be. */
export type ScanView =
  | { kind: "relay"; hostName: string; sas: string }
  | { kind: "direct"; hostName: string; address: string; plaintext: boolean }

export interface HostStatus {
  online: boolean
  /** The route that answered. */
  via?: "direct" | "relay" | null
  code: string | null
}

/** How far the download of a computer's page is (`Native.open`). */
export interface OpenProgress {
  id: string
  done: number
  total: number
}

/** A computer of the previous Codeg app, not added yet. */
export interface PendingImport {
  id: string
  name: string
  address: string
  plaintext: boolean
  /** Plain http:// the user has not agreed to: not contacted until then. */
  needsConsent: boolean
  /** Why it will not be added (an error code); null while it is tried. */
  failed: string | null
  /** What the last try ran into (an error code), while it is tried. */
  lastError: string | null
}

export interface ImportResult {
  /** How many computers were added. */
  imported: number
  pending: PendingImport[]
}

/** The signed-in SpaceRing account. */
export interface SrnUser {
  /** The SRN number. */
  srn: string
  /** May be empty. */
  name: string
}

/** One of the account's computers (its signatures checked by the app). */
export interface SrnHost {
  hostId: string
  name: string
  /** Its relay region's name, in the launcher's language. */
  region: string | null
  /** Not seen on the relay for a while: probably off (a hint). */
  offline: boolean
  /** The id of the phone's own entry for it, when it was added already. */
  added: string | null
  /** False: Codeg on the computer has to be updated first. */
  canPair: boolean
}

export interface SrnPairView {
  hostName: string
}

export interface Native {
  state(): Promise<LauncherState>
  addDirect(args: AddDirect): Promise<HostView>
  /** Step 1 of adding by code: reads it and gets in touch with the computer. */
  scan(text: string): Promise<ScanView>
  /** Step 2: waits until the user allows this phone on the computer. */
  pair(acceptPlaintext: boolean): Promise<HostView>
  /** Stops opening or pairing. */
  cancel(): Promise<void>
  status(id: string): Promise<HostStatus>
  open(id: string): Promise<void>
  remove(id: string): Promise<void>
  rename(id: string, name: string): Promise<HostView>
  /**
   * Which route opens a computer with both. Choosing a plain `http://` LAN
   * route the app added by itself needs `acceptPlaintext`.
   */
  setRoute(
    id: string,
    route: RoutePreference,
    acceptPlaintext: boolean
  ): Promise<HostView>
  /**
   * Reads a QR code with the camera, behind this page (made transparent
   * meanwhile, see `Launcher`); null when the scan is cancelled.
   */
  scanCode(): Promise<string | null>
  /** Stops a running `scanCode` (it answers null). */
  cancelScan(): Promise<void>
  /**
   * Opens the app's page in the system settings (camera, local network).
   */
  openSettings(): Promise<void>
  /** The previous Codeg app's computers not added yet (nothing contacted). */
  pendingImports(): Promise<PendingImport[]>
  /** Adds those that can be reached now. */
  importPending(): Promise<ImportResult>
  /** The user agreed to plain http:// for one: added now if it answers. */
  allowPlaintextImport(id: string): Promise<ImportResult>
  /** Drops one the user does not want; answers the rest. */
  forgetPending(id: string): Promise<PendingImport[]>
  /** The signed-in SpaceRing account; null when signed out. */
  srnAccount(): Promise<SrnUser | null>
  /** Signs in to SpaceRing in the system browser. */
  srnSignIn(): Promise<SrnUser>
  srnSignOut(): Promise<void>
  /** The account's computers, region names in `locale`. */
  srnHosts(locale: string): Promise<SrnHost[]>
  /**
   * Step 1 of adding one of them: gets in touch with it. Step 2 is `pair`
   * (the user allows this phone on the computer).
   */
  srnPair(hostId: string): Promise<SrnPairView>
  /** Android: where codeg.app links are let into the app. */
  srnOpenLinkSettings(): Promise<void>
  /**
   * The pairing link the system opened the app with (a computer's code
   * scanned with the phone's camera app, or a link tapped), once; null when
   * none waits.
   */
  takeLink(): Promise<string | null>
  /**
   * The computer of the notification the user tapped (the app was opened,
   * or brought back, with it), once; null when none waits. Its page shows
   * the conversation when it opens.
   */
  takePushOpen(): Promise<string | null>
}

/** The text of a rejection: plugins reject with `{ message }`. */
export function messageOf(err: unknown): string {
  if (typeof err === "string") return err
  if (err && typeof err === "object") {
    const message = (err as { message?: unknown }).message
    if (typeof message === "string") return message
  }
  return String(err)
}

export function asCommandError(err: unknown): CommandError {
  if (
    err &&
    typeof err === "object" &&
    typeof (err as CommandError).code === "string"
  ) {
    const { code, detail } = err as CommandError
    return { code, detail: typeof detail === "string" ? detail : "" }
  }
  return { code: "internal", detail: messageOf(err) }
}

/**
 * What a rejected scan means: null when it was cancelled, else the error to
 * show. The barcode scanner plugin rejects with plain messages.
 */
export function scanFailure(err: unknown): CommandError | null {
  const message = messageOf(err)
  if (/cancel/i.test(message)) return null
  if (/no camera/i.test(message)) {
    return { code: "camera_unavailable", detail: "" }
  }
  if (/denied|permission/i.test(message)) {
    return { code: "camera_denied", detail: "" }
  }
  return { code: "internal", detail: message }
}

export function isCancelled(err: unknown): boolean {
  return asCommandError(err).code === "cancelled"
}

type PermissionState = "granted" | "denied" | "prompt" | "prompt-with-rationale"

async function cameraAllowed(): Promise<boolean> {
  const current = await invoke<{ camera: PermissionState }>(
    "plugin:barcode-scanner|check_permissions"
  )
  if (current.camera === "granted") return true
  if (current.camera === "denied") return false
  const asked = await invoke<{ camera: PermissionState }>(
    "plugin:barcode-scanner|request_permissions",
    { permissions: ["camera"] }
  )
  return asked.camera === "granted"
}

async function scanCode(): Promise<string | null> {
  if (!(await cameraAllowed())) {
    throw { code: "camera_denied", detail: "" } satisfies CommandError
  }
  try {
    // Windowed: the camera goes behind this (transparent) page, which shows
    // the frame and the way out; the plugin's own view has neither.
    const result = await invoke<{ content: string }>(
      "plugin:barcode-scanner|scan",
      { windowed: true, formats: ["QR_CODE"] }
    )
    return result.content
  } catch (err) {
    const failure = scanFailure(err)
    if (failure === null) return null
    throw failure
  }
}

async function cancelScan(): Promise<void> {
  await invoke("plugin:barcode-scanner|cancel")
}

export const tauriNative: Native = {
  state: () => invoke<LauncherState>("launcher_state"),
  addDirect: (args) => invoke<HostView>("host_add_direct", { ...args }),
  scan: (text) => invoke<ScanView>("host_scan", { text }),
  pair: (acceptPlaintext) => invoke<HostView>("host_pair", { acceptPlaintext }),
  cancel: () => invoke<void>("operation_cancel"),
  status: (id) => invoke<HostStatus>("host_status", { id }),
  open: (id) => invoke<void>("host_open", { id }),
  remove: (id) => invoke<void>("host_remove", { id }),
  rename: (id, name) => invoke<HostView>("host_rename", { id, name }),
  setRoute: (id, route, acceptPlaintext) =>
    invoke<HostView>("host_set_route", { id, route, acceptPlaintext }),
  scanCode,
  cancelScan,
  openSettings: () => invoke<void>("plugin:barcode-scanner|open_app_settings"),
  pendingImports: () => invoke<PendingImport[]>("legacy_pending"),
  importPending: () => invoke<ImportResult>("legacy_import"),
  allowPlaintextImport: (id) =>
    invoke<ImportResult>("legacy_allow_plaintext", { id }),
  forgetPending: (id) => invoke<PendingImport[]>("legacy_forget", { id }),
  srnAccount: () => invoke<SrnUser | null>("srn_account"),
  srnSignIn: () => invoke<SrnUser>("srn_sign_in"),
  srnSignOut: () => invoke<void>("srn_sign_out"),
  srnHosts: (locale) => invoke<SrnHost[]>("srn_hosts", { locale }),
  srnPair: (hostId) => invoke<SrnPairView>("srn_pair", { hostId }),
  srnOpenLinkSettings: () => invoke<void>("srn_open_link_settings"),
  takeLink: () => invoke<string | null>("app_link_take"),
  takePushOpen: () => invoke<string | null>("push_open_take"),
}

/**
 * Calls `onLink` whenever the app has a pairing link waiting for this page
 * (`app_link::receive`): the event says only that, `takeLink` hands it out.
 * Resolves once listening.
 */
export async function listenForLinks(onLink: () => void): Promise<void> {
  await listen("app-link", () => onLink())
}

/**
 * Calls `onOpen` whenever a tapped notification waits for this page
 * (`push_open::receive`): the event says only that, `takePushOpen` hands it
 * out. Resolves once listening.
 */
export async function listenForPushOpens(onOpen: () => void): Promise<void> {
  await listen("push-open", () => onOpen())
}

/** Calls `onProgress` as the page of a computer being opened downloads. */
export async function listenForProgress(
  onProgress: (progress: OpenProgress) => void
): Promise<void> {
  await listen<OpenProgress>("open-progress", (event) =>
    onProgress(event.payload)
  )
}
