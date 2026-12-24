let region: HTMLElement | null = null
let timer: number | undefined

/**
 * Says `text` to a screen reader. The region is the page's, not the bar's:
 * one that comes into the document with its text already in it is not read,
 * and the bar is gone when there is something to say of the end.
 */
export function announce(text: string): void {
  if (!region?.isConnected) {
    region = document.createElement("div")
    region.setAttribute("role", "status")
    region.setAttribute("aria-live", "polite")
    region.className = "sr-only"
    document.body.append(region)
  }
  const target = region
  target.textContent = ""
  window.clearTimeout(timer)
  timer = window.setTimeout(() => {
    target.textContent = text
  }, 50)
}
