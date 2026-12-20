/**
 * The launcher's calls into the app (`src-tauri/apps/codeg-mobile/src/
 * commands.rs`). Only the launcher has IPC: the computers' pages are remote
 * origins without any. Errors come back as `{ code, detail }`: `code` picks
 * the message the launcher shows.
 */
import { invoke } from "@tauri-apps/api/core"

export interface HostView {
  id: string
  name: string
  /** How the app reaches it. */
  route: "direct" | "relay"
  /** The direct address, for the list's second line. */
  address: string | null
  plaintext: boolean
  lastOpenedAt: number | null
  createdAt: number
  hostVersion: string | null
}

export interface LauncherState {
  /** Most recently used first. */
  hosts: HostView[]
  lastOpened: string | null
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
  code: string | null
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
  /** Reads a QR code with the camera; null when the user backs out. */
  scanCode(): Promise<string | null>
  /** Opens the app's page in the system settings (camera permission). */
  openSettings(): Promise<void>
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
  return { code: "internal", detail: String(err) }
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
    const result = await invoke<{ content: string }>(
      "plugin:barcode-scanner|scan",
      { windowed: false, formats: ["QR_CODE"] }
    )
    return result.content
  } catch (err) {
    // Backing out of the camera view rejects the scan.
    if (/cancel/i.test(String(err))) return null
    throw { code: "internal", detail: String(err) } satisfies CommandError
  }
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
  scanCode,
  openSettings: () => invoke<void>("plugin:barcode-scanner|open_app_settings"),
}
