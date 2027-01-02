/**
 * Installing the Shell and keeping its storage: the "add to Home Screen"
 * offer on iOS, the Home Screen name, and the browser checks run at start.
 */

/** Where codeg-relay serves the manifest; `?name=` puts the Host in it. */
export const MANIFEST_URL = "/__relay/manifest.webmanifest"
const DEFAULT_NAME = "Codeg"

/**
 * Whether `ua` is Safari on an iPhone, iPad or iPod. iPadOS asks for
 * desktop sites with a Mac user agent; only touch support tells it apart.
 * Other browsers on iOS add their own token, and in-app web views lack
 * `Safari/`.
 */
export function isIosSafari(ua: string, maxTouchPoints: number): boolean {
  const ipad = /Macintosh/.test(ua) && maxTouchPoints > 1
  const ios = ipad || /iPhone|iPad|iPod/.test(ua)
  if (!ios || !/Safari\//.test(ua)) return false
  return !/CriOS|FxiOS|EdgiOS|OPiOS|OPT\/|GSA\/|YaBrowser|DuckDuckGo/.test(ua)
}

export interface Platform {
  userAgent: string
  maxTouchPoints: number
  /** Opened from the Home Screen (or installed as an app elsewhere). */
  standalone: boolean
}

/**
 * Whether to offer "add to Home Screen": only Safari on iOS in a tab. On
 * iOS a Home Screen app keeps its storage (Safari clears a site's after
 * 7 days unused) and is the only way to get push notifications, but it
 * does not share Safari's storage, so it has to pair once itself. Other
 * browsers offer installing on their own.
 */
export function offersInstall(platform: Platform): boolean {
  return (
    !platform.standalone &&
    isIosSafari(platform.userAgent, platform.maxTouchPoints)
  )
}

/**
 * Whether to offer opening the Codeg app: in a tab on a phone or tablet it
 * runs on (iPadOS as in {@link isIosSafari}).
 */
export function offersApp(platform: Platform): boolean {
  const { userAgent, maxTouchPoints, standalone } = platform
  const ipad = /Macintosh/.test(userAgent) && maxTouchPoints > 1
  return !standalone && (ipad || /iPhone|iPad|iPod|Android/.test(userAgent))
}

export function currentPlatform(): Platform {
  if (typeof navigator === "undefined") {
    return { userAgent: "", maxTouchPoints: 0, standalone: false }
  }
  const nav = navigator as Navigator & { standalone?: boolean }
  const displayStandalone =
    typeof matchMedia === "function" &&
    matchMedia("(display-mode: standalone)").matches
  const touchPoints = nav.maxTouchPoints
  return {
    userAgent: typeof nav.userAgent === "string" ? nav.userAgent : "",
    maxTouchPoints: typeof touchPoints === "number" ? touchPoints : 0,
    standalone: nav.standalone === true || displayStandalone,
  }
}

/**
 * Names this page after the computer (null: no computer), so that a Home
 * Screen with several computers does not show them all as "Codeg": the
 * manifest (codeg-relay fills `?name=` in), the iOS title and the tab.
 */
export function applyHostName(
  name: string | null,
  doc: Document = document
): void {
  const label = name && name.trim() !== "" ? name : null
  const manifest = doc.querySelector('link[rel="manifest"]')
  if (manifest) {
    const href = label
      ? `${MANIFEST_URL}?name=${encodeURIComponent(label)}`
      : MANIFEST_URL
    manifest.setAttribute("href", href)
  }
  const title = doc.querySelector('meta[name="apple-mobile-web-app-title"]')
  title?.setAttribute("content", label ?? DEFAULT_NAME)
  doc.title = label ?? DEFAULT_NAME
}

/** The part of `SubtleCrypto` the support check uses. */
export interface KeyGenerator {
  generateKey(
    algorithm: { name: string },
    extractable: boolean,
    usages: KeyUsage[]
  ): Promise<unknown>
}

/**
 * Whether WebCrypto has the curves the Shell needs: X25519 (the Noise
 * handshake, the device key) and Ed25519 (checking the computer's identity
 * when pairing). Checked at start, so an old browser gets a clear message
 * instead of an obscure failure halfway through pairing.
 */
export async function cryptoSupported(
  subtle: KeyGenerator | undefined = globalThis.crypto?.subtle
): Promise<boolean> {
  if (!subtle) return false
  try {
    await Promise.all([
      subtle.generateKey({ name: "X25519" }, false, ["deriveBits"]),
      subtle.generateKey({ name: "Ed25519" }, false, ["sign", "verify"]),
    ])
    return true
  } catch {
    return false
  }
}

/** Copies `text`; false when the browser refused. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    return false
  }
}
