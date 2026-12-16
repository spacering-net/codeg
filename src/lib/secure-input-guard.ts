/**
 * Guards against macOS WKWebView leaving Carbon Secure Event Input
 * (`EnableSecureEventInput`) and Roman-only input-source locales
 * (`NSAllRomanInputSourcesLocaleIdentifier`) stuck after a focused
 * `<input type="password">` is submitted, hidden, or unloaded.
 *
 * WebKit's `WebViewImpl::updateSecureInputState()` tracks
 * `editorState().isInPasswordField`. When a focused password input is removed
 * from the DOM, disabled on form submit, or hidden with its window without a
 * prior `blur()`, WebKit can retain stale password-field state and re-lock CJK
 * IMEs to English. Explicitly blurring an active password input at those
 * lifecycle boundaries forces WebCore to flush `isInPasswordField = false`.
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

  const onWindowBlur = () => {
    blurActivePasswordInput(doc)
  }

  const onPageHide = () => {
    blurActivePasswordInput(doc)
  }

  const onVisibilityChange = () => {
    if (doc.visibilityState === "hidden") {
      blurActivePasswordInput(doc)
    }
  }

  // Capture phase runs before React's `onSubmit` can disable or unmount the
  // dialog containing the focused password input.
  const onSubmitCapture = () => {
    blurActivePasswordInput(doc)
  }

  win.addEventListener("blur", onWindowBlur)
  win.addEventListener("pagehide", onPageHide)
  doc.addEventListener("visibilitychange", onVisibilityChange)
  doc.addEventListener("submit", onSubmitCapture, true)

  return () => {
    win.removeEventListener("blur", onWindowBlur)
    win.removeEventListener("pagehide", onPageHide)
    doc.removeEventListener("visibilitychange", onVisibilityChange)
    doc.removeEventListener("submit", onSubmitCapture, true)
  }
}
