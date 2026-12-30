"use client"

import { useEffect, useState } from "react"
import { Check, Copy } from "lucide-react"

import { Button } from "@/components/ui/button"
import { copyTextToClipboard } from "@/lib/utils"

const COPIED_RESET_MS = 2000

interface CopyButtonProps {
  text: string
  label: string
  copiedLabel: string
  variant?: "outline" | "ghost"
  size?: "xs" | "sm"
}

/** Copies `text`; says so on itself for a moment. */
export function CopyButton({
  text,
  label,
  copiedLabel,
  variant = "outline",
  size = "sm",
}: CopyButtonProps) {
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(false), COPIED_RESET_MS)
    return () => clearTimeout(timer)
  }, [copied])

  return (
    <Button
      type="button"
      variant={variant}
      size={size}
      onClick={() => {
        void copyTextToClipboard(text).then((ok) => {
          if (ok) setCopied(true)
        })
      }}
    >
      {copied ? <Check aria-hidden /> : <Copy aria-hidden />}
      {copied ? copiedLabel : label}
    </Button>
  )
}
