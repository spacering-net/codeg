"use client"

import * as React from "react"

import { blurPasswordInputIfFocused } from "@/lib/secure-input-guard"
import { cn } from "@/lib/utils"

function Input({
  className,
  type,
  ref,
  ...props
}: React.ComponentProps<"input">) {
  const internalRef = React.useRef<HTMLInputElement | null>(null)

  const mergedRef = React.useCallback(
    (node: HTMLInputElement | null) => {
      internalRef.current = node
      if (typeof ref === "function") {
        const cleanup = ref(node)
        if (typeof cleanup === "function") {
          return () => {
            internalRef.current = null
            cleanup()
          }
        }
        return
      }
      if (ref != null) {
        ref.current = node
      }
    },
    [ref]
  )

  React.useLayoutEffect(() => {
    const node = internalRef.current
    return () => {
      // Blur focused password inputs before React detaches them from the DOM
      // so macOS WKWebView flushes `isInPasswordField = false` and releases
      // Carbon Secure Event Input / Roman-only IME restrictions.
      blurPasswordInputIfFocused(node)
    }
  }, [])

  return (
    <input
      ref={mergedRef}
      type={type}
      data-slot="input"
      className={cn(
        "bg-input/30 border-input focus-visible:border-ring focus-visible:ring-ring/50 aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 aria-invalid:border-destructive dark:aria-invalid:border-destructive/50 h-9 rounded-4xl border px-3 py-1 text-base transition-colors file:h-7 file:text-sm file:font-medium focus-visible:ring-[3px] aria-invalid:ring-[3px] md:text-sm file:text-foreground placeholder:text-muted-foreground w-full min-w-0 outline-none file:inline-flex file:border-0 file:bg-transparent disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 read-only:bg-muted/40 read-only:text-muted-foreground read-only:cursor-default",
        className
      )}
      {...props}
    />
  )
}

export { Input }
