/**
 * Guards against macOS WKWebView keeping Carbon Secure Event Input
 * (`EnableSecureEventInput`) and Roman-only input-source locales
 * (`NSAllRomanInputSourcesLocaleIdentifier`) on after a focused
 * `<input type="password">` is disabled or hidden in place.
 *
 * WebKit's `WebViewImpl::updateSecureInputState()` follows
 * `editorState().isInPasswordField`. Disabling a focused password input (the
 * usual submit-in-flight pattern) or hiding it with CSS leaves that state set
 * while the window stays key — and it comes back each time the window becomes
 * key again — until focus moves to another field. Blurring the field before
 * submit handlers run clears it.
 *
 * Window blur, occlusion and hiding need no guard: WebKit already drops secure
 * input when its window resigns key or closes. Blurring there would also lose
 * the field's focus for the user's return (switching apps to copy a key and
 * pasting it back).
 */

export function isPasswordInput(el: Element | null): el is HTMLInputElement {
  return (
    el !== null &&
    el.tagName === "INPUT" &&
    (el as HTMLInputElement).type === "password"
  )
}

export function blurPasswordInputIfFocused(
  el: HTMLInputElement | null
): boolean {
  if (!el || el.type !== "password") return false
  const doc = el.ownerDocument
  if (!doc || doc.activeElement !== el) return false
  el.blur()
  return true
}

export function blurActivePasswordInput(
  doc: Document | undefined = typeof document !== "undefined"
    ? document
    : undefined
): boolean {
  if (!doc) return false
  const active = doc.activeElement
  if (!isPasswordInput(active)) return false
  active.blur()
  return true
}

export function installSecureInputGuard(
  win: Window | undefined = typeof window !== "undefined" ? window : undefined,
  doc: Document | undefined = typeof document !== "undefined"
    ? document
    : undefined
): () => void {
  if (!win || !doc) return () => {}

  const onPageHide = () => {
    blurActivePasswordInput(doc)
  }

  // Capture phase runs before React's `onSubmit` can disable or unmount the
  // dialog containing the focused password input.
  const onSubmitCapture = () => {
    blurActivePasswordInput(doc)
  }

  win.addEventListener("pagehide", onPageHide)
  doc.addEventListener("submit", onSubmitCapture, true)

  return () => {
    win.removeEventListener("pagehide", onPageHide)
    doc.removeEventListener("submit", onSubmitCapture, true)
  }
}
