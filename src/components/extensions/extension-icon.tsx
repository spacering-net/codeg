"use client"

/**
 * An icon an extension names (`IconRef`): a package image (shown from the
 * snapshot's `media` data URL) or a lucide icon name; anything else falls
 * back to `fallback`. U3 replaces this file; U6 uses it too. Export name and
 * props are final.
 */

import type { LucideIcon } from "lucide-react"

import type {
  ExtensionContributions,
  IconRef,
} from "@/lib/extensions/types.gen"

export interface ExtensionIconProps {
  /** The icon as declared; absent = `fallback`. */
  icon: IconRef | null | undefined
  /** Its extension, for `media`. */
  extension: ExtensionContributions
  /** Shown when the icon is absent or cannot be resolved. */
  fallback: LucideIcon
  className?: string
}

export function ExtensionIcon({
  fallback: Fallback,
  className,
}: ExtensionIconProps) {
  // NOT_IMPLEMENTED(U3): resolve the image or the lucide name.
  return <Fallback data-ext-stub="U3" className={className} aria-hidden />
}
