/**
 * The device name shown to the Host user at approval (msg1 `name`). The user
 * may edit it before pairing; the default is derived from the user agent.
 */
import { kvBackend } from "./db.ts"

const DEVICE_NAME_KEY = "deviceName"
const MAX_DEVICE_NAME = 64

function detectPlatform(ua: string): string {
  if (/iPhone/.test(ua)) return "iPhone"
  if (/iPad/.test(ua)) return "iPad"
  if (/Android/.test(ua)) return "Android"
  if (/CrOS/.test(ua)) return "ChromeOS"
  // iPadOS asks for desktop sites with a Mac user agent; that is fine here.
  if (/Macintosh|Mac OS X/.test(ua)) return "Mac"
  if (/Windows/.test(ua)) return "Windows"
  if (/Linux/.test(ua)) return "Linux"
  return ""
}

function detectBrowser(ua: string): string {
  // Order matters: Edge and Opera carry "Chrome", Chrome carries "Safari",
  // and iOS browsers use their own tokens on top of WebKit.
  if (/EdgiOS|EdgA|Edg\//.test(ua)) return "Edge"
  if (/OPR\/|Opera/.test(ua)) return "Opera"
  if (/FxiOS|Firefox\//.test(ua)) return "Firefox"
  if (/CriOS|Chrome\//.test(ua)) return "Chrome"
  if (/Safari\//.test(ua)) return "Safari"
  return ""
}

/** `"Chrome on Mac"`, `"Safari on iPhone"`, … or `"Browser"`. */
export function defaultDeviceName(ua: string): string {
  const browser = detectBrowser(ua)
  const platform = detectPlatform(ua)
  if (browser && platform) return `${browser} on ${platform}`
  return browser || platform || "Browser"
}

export function currentUserAgent(): string {
  if (typeof navigator === "undefined") return ""
  return typeof navigator.userAgent === "string" ? navigator.userAgent : ""
}

/** Trims and bounds a user-entered name; empty means "use the default". */
export function normalizeDeviceName(name: string): string {
  return Array.from(name.trim()).slice(0, MAX_DEVICE_NAME).join("")
}

export async function loadDeviceName(): Promise<string> {
  const kv = await kvBackend()
  const stored = await kv.get<unknown>("meta", DEVICE_NAME_KEY)
  if (typeof stored === "string" && stored.trim() !== "") return stored
  return defaultDeviceName(currentUserAgent())
}

export async function saveDeviceName(name: string): Promise<void> {
  const kv = await kvBackend()
  const value = normalizeDeviceName(name)
  if (value === "") await kv.delete("meta", DEVICE_NAME_KEY)
  else await kv.put("meta", DEVICE_NAME_KEY, value)
}
