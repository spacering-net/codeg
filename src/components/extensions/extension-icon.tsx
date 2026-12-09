"use client"

/**
 * An icon an extension names (`IconRef`): a package image (shown from the
 * snapshot's `media` data URL) or a lucide icon name; anything else falls
 * back to `fallback`. U6 uses it too. Export name and props are final.
 *
 * The form decides which it is, as `codeg_extension::manifest::IconRef`
 * does: a value with `/` or `.` is a package file, anything else an icon
 * name (`layout-dashboard`). A lucide icon is loaded on demand
 * (`lucide-react/dynamic`), so naming one does not pull every icon into the
 * bundle; until it has loaded nothing is drawn in its place.
 */

import type { LucideIcon } from "lucide-react"
import { DynamicIcon, iconNames, type IconName } from "lucide-react/dynamic"

import type {
  ExtensionContributions,
  IconRef,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import { selectMediaUrl } from "@/stores/extensions-store"

export interface ExtensionIconProps {
  /** The icon as declared; absent = `fallback`. */
  icon: IconRef | null | undefined
  /** Its extension, for `media`. */
  extension: ExtensionContributions
  /** Shown when the icon is absent or cannot be resolved. */
  fallback: LucideIcon
  className?: string
}

const LUCIDE_NAMES: ReadonlySet<string> = new Set<string>(iconNames)

function isLucideName(name: string): name is IconName {
  return LUCIDE_NAMES.has(name)
}

/** `IconRef`'s rule: a package file has a `/` or a `.`. */
function isPackageFile(icon: string): boolean {
  return icon.includes("/") || icon.includes(".")
}

/** Only an image the backend inlined is shown, never a URL to fetch. */
function isInlineImage(url: string | null): url is string {
  return url !== null && url.startsWith("data:image/")
}

export function ExtensionIcon({
  icon,
  extension,
  fallback: Fallback,
  className,
}: ExtensionIconProps) {
  if (icon && isPackageFile(icon)) {
    const url = selectMediaUrl(extension, icon)
    if (isInlineImage(url)) {
      return (
        // A data URL from the extension's own package: next/image has
        // nothing to optimise here.
        // eslint-disable-next-line @next/next/no-img-element
        <img
          src={url}
          alt=""
          aria-hidden="true"
          draggable={false}
          data-extension-icon="image"
          className={cn("shrink-0 object-contain", className)}
        />
      )
    }
  } else if (icon && isLucideName(icon)) {
    return (
      <DynamicIcon
        name={icon}
        aria-hidden="true"
        data-extension-icon={icon}
        className={className}
      />
    )
  }
  return (
    <Fallback
      aria-hidden="true"
      data-extension-icon="fallback"
      className={className}
    />
  )
}
