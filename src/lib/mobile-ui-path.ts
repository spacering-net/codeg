/**
 * Whether `pathname` is the phone UI's route (`/mobile`). A static export may
 * serve the page as `/mobile`, `/mobile/` or `/mobile.html` depending on the
 * server. Kept apart from `mobile-ui.ts` so the tab store can read it at load
 * without pulling in the platform layer.
 */
export function isMobileUiPath(pathname: string): boolean {
  return /^\/mobile(?:\.html)?\/?$/.test(pathname)
}
