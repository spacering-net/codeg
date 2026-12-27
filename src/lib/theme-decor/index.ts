export { compileFrameDecor, compileThemeDecor } from "./compile"
export { startParticles, type DecorRun } from "./particles"
export { checkThemeDecor, DecorError, sanitizeThemeDecor } from "./sanitize"
export { startWelcomeStage, type WelcomeStage } from "./welcome"
export type * from "./types"

import { CUSTOM_CSS_ELEMENT_ID } from "@/lib/custom-style"

/** The one element a theme's decor lives in: emptied, none of it is left. */
export const THEME_DECOR_ELEMENT_ID = "codeg-theme-decor"

/** Puts a compiled decor on the page, or with `""` takes it off. */
export function applyThemeDecor(css: string): void {
  const root = document.documentElement
  const current = document.getElementById(THEME_DECOR_ELEMENT_ID)
  if (!css) {
    current?.remove()
    root.removeAttribute("data-theme-decor")
    return
  }
  const style = current ?? document.createElement("style")
  style.id = THEME_DECOR_ELEMENT_ID
  if (style.textContent !== css) style.textContent = css
  if (!current) {
    // Ahead of the user's own CSS, which has the last word.
    document.head.insertBefore(
      style,
      document.getElementById(CUSTOM_CSS_ELEMENT_ID)
    )
  }
  root.setAttribute("data-theme-decor", "")
}
