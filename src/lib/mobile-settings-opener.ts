/**
 * "Open Settings" inside the phone UI. The phone has no Settings window: its
 * Settings pages are screens of the Settings tab, so while the phone UI is
 * mounted (`MobileShell`) it registers how to open one in place, and every
 * "open Settings" — `openSettingsWindow`, a page leading to another page —
 * asks here first. Nothing registered (the desktop, `/workspace`): the
 * caller does what it always did.
 */

export interface MobileSettingsTarget {
  /** A Settings page id (`settings-catalog`); one the phone leaves out or
   *  does not know opens the Settings tab itself. */
  section?: string | null
  /** The agent to open, on the agents page. */
  agentType?: string | null
  /** The connection of that agent to open. */
  source?: string | null
}

export type MobileSettingsOpener = (target: MobileSettingsTarget) => void

let opener: MobileSettingsOpener | null = null

/** Registered by the phone UI while it is mounted; returns the unregister. */
export function setMobileSettingsOpener(fn: MobileSettingsOpener): () => void {
  opener = fn
  return () => {
    if (opener === fn) opener = null
  }
}

/** Opens `target` in the phone UI's Settings tab, when the phone UI is
 *  here: `true`. `false` — not the phone UI, the caller opens it its way. */
export function openInMobileSettings(target: MobileSettingsTarget): boolean {
  if (opener === null) return false
  opener(target)
  return true
}
