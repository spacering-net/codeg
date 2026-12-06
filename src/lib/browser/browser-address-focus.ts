"use client"

/**
 * The browser's address bar is not a component anyone can hold a ref to from
 * outside the tab that owns it — the tab is native surface, and the bar lives
 * in whichever view is mounted for it. So a shortcut or a palette entry asks
 * for "the address bar that is on screen" and lets it answer.
 */
export const BROWSER_ADDRESS_FOCUS_EVENT = "codeg:focus-browser-address"

/** The ask in flight, and the bar that answered it. Two bars can be mounted at
 *  once (a transcript drawer beside a file column); only one may claim an ask,
 *  or the second steals the caret straight back. */
let currentAsk: Event | null = null
let answeredBy: Event | null = null

/** Claim an ask. False when another bar already answered this one. */
export function claimBrowserAddressFocus(event: Event): boolean {
  if (answeredBy === event) return false
  answeredBy = event
  return true
}

/** True while an ask is the one being delivered. */
export function isCurrentAddressFocusAsk(event: Event): boolean {
  return currentAsk === event
}

/**
 * Ask whichever address bar is on screen to take the keyboard. Dispatch is
 * synchronous, so the answer is known on return: false means no bar was laid
 * out to take it.
 */
export function requestBrowserAddressFocus(): boolean {
  if (typeof window === "undefined") return false
  const ask = new Event(BROWSER_ADDRESS_FOCUS_EVENT)
  currentAsk = ask
  answeredBy = null
  window.dispatchEvent(ask)
  return answeredBy === ask
}
