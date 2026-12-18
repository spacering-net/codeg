"use client"

import { useEffect } from "react"

/**
 * Keeps `--kb-inset` on the document root at the on-screen keyboard's height,
 * in CSS pixels, so a screen's bottom edge can stay above it
 * (`pb-[max(env(safe-area-inset-bottom),var(--kb-inset))]`) — a CSS variable,
 * not React state, so typing never re-renders anything (plan §4).
 *
 * A native wrapper's own figure wins when it reports one
 * (`window.__codegShell.keyboardInset`); otherwise it is what the visual
 * viewport leaves of the layout viewport. Written at most once a frame.
 */
export function readKeyboardInset(win: Window = window): number {
  const shell = (
    win as unknown as { __codegShell?: { keyboardInset?: unknown } }
  ).__codegShell
  if (shell && typeof shell.keyboardInset === "number") {
    return Math.max(0, Math.round(shell.keyboardInset))
  }
  const vv = win.visualViewport
  if (!vv) return 0
  return Math.max(0, Math.round(win.innerHeight - vv.height - vv.offsetTop))
}

export function useKeyboardInset(): void {
  useEffect(() => {
    const root = document.documentElement
    let frame = 0
    let last = -1
    const write = () => {
      frame = 0
      const inset = readKeyboardInset()
      if (inset === last) return
      last = inset
      root.style.setProperty("--kb-inset", `${inset}px`)
    }
    const schedule = () => {
      if (frame === 0) frame = requestAnimationFrame(write)
    }
    write()
    const vv = window.visualViewport
    vv?.addEventListener("resize", schedule)
    vv?.addEventListener("scroll", schedule)
    window.addEventListener("resize", schedule)
    window.addEventListener("codeg:shell-keyboard", schedule)
    return () => {
      if (frame !== 0) cancelAnimationFrame(frame)
      vv?.removeEventListener("resize", schedule)
      vv?.removeEventListener("scroll", schedule)
      window.removeEventListener("resize", schedule)
      window.removeEventListener("codeg:shell-keyboard", schedule)
      root.style.removeProperty("--kb-inset")
    }
  }, [])
}
