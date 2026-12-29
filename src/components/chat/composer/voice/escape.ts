import { useEffect, useRef, type RefObject } from "react"

import { isImeCompositionKey } from "@/lib/ime-composition"
import { isOnScreen } from "@/lib/voice/shortcut"

/** What closes on Escape before a dictation is given up: dialogs, menus, and
 *  the composer's own `@` and `/` lists, two of which carry no role. */
const LAYERS = [
  '[role="dialog"]',
  '[role="alertdialog"]',
  '[role="menu"]',
  '[role="listbox"]',
  '[data-testid="slash-menu"]',
  "body > [data-placement]",
].join(", ")

const TYPED_IN =
  'input, textarea, [contenteditable="true"], [data-terminal-panel-region="true"]'

function layerIsOpenOver(bar: Element): boolean {
  for (const layer of document.querySelectorAll(LAYERS)) {
    // The dialog the composer is in, one fading out, one under a modal.
    if (
      layer.contains(bar) ||
      layer.getAttribute("data-state") === "closed" ||
      layer.hasAttribute("data-closed") ||
      layer.closest('[aria-hidden="true"]')
    ) {
      continue
    }
    if (isOnScreen(layer)) return true
  }
  return false
}

function isForBar(event: KeyboardEvent, bar: Element): boolean {
  if (event.key !== "Escape" || event.defaultPrevented) return false
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) {
    return false
  }
  if (isImeCompositionKey(event)) return false
  if (!isOnScreen(bar) || layerIsOpenOver(bar)) return false
  const { target } = event
  if (!(target instanceof Element)) return true
  const composer = bar.closest(".codeg-composer-chrome") ?? bar
  if (composer.contains(target)) return true
  // Escape means something of its own in another field or a terminal.
  return !target.closest(TYPED_IN)
}

function take(event: KeyboardEvent): void {
  event.preventDefault()
  event.stopImmediatePropagation()
}

/** Takes the repeats of an Escape still held: the bar is gone by then, and
 *  they would go on to cancel what is under it. */
function takeRepeats(): void {
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape" && event.repeat) take(event)
    else done()
  }
  const done = () => {
    window.removeEventListener("keydown", onKeyDown, true)
    window.removeEventListener("keyup", done, true)
    window.removeEventListener("blur", done)
  }
  window.addEventListener("keydown", onKeyDown, true)
  window.addEventListener("keyup", done, true)
  window.addEventListener("blur", done)
}

/**
 * While `active`, Escape is the bar's: ahead of the dialog the composer is
 * in, of a queued message being edited, of anything that would stop the
 * agent. On `window` while capturing, since Radix listens on `document`.
 */
export function useVoiceEscape(
  barRef: RefObject<HTMLElement | null>,
  active: boolean,
  onEscape: () => void
): void {
  const latest = useRef(onEscape)
  useEffect(() => {
    latest.current = onEscape
  })
  useEffect(() => {
    if (!active) return
    const onKeyDown = (event: KeyboardEvent) => {
      const bar = barRef.current
      if (!bar || !isForBar(event, bar)) return
      take(event)
      if (event.repeat) return
      takeRepeats()
      latest.current()
    }
    window.addEventListener("keydown", onKeyDown, true)
    return () => window.removeEventListener("keydown", onKeyDown, true)
  }, [active, barRef])
}
