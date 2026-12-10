"use client"

/**
 * An icon an extension names (`IconRef`): a package image (shown from the
 * snapshot's `media` data URL) or a lucide icon name; anything else falls
 * back to `fallback`. U6 uses it too. Export name and props are final.
 *
 * The form decides which it is, as `codeg_extension::manifest::IconRef`
 * does: a value with `/` or `.` is a package file, anything else an icon
 * name (`layout-dashboard`). A lucide icon is loaded on demand: the
 * name-to-module map (`lucide-react/dynamic`, ~110 KB) only when an
 * extension's lucide icon is first drawn, then that icon's own module, so
 * the always-loaded shell that imports this pulls in neither. Until the icon
 * has loaded an empty box of the same size holds its place; a name lucide
 * does not have falls back.
 */

import { createElement, useEffect, useState } from "react"
import type { LucideIcon } from "lucide-react"
import type { DynamicIconModule } from "lucide-react/dynamic"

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

type LucideImports = Readonly<Record<string, () => Promise<DynamicIconModule>>>

/** The name-to-module map, imported on the first lucide icon drawn. */
let lucideImports: Promise<LucideImports> | null = null

/** Icons loaded so far by name; `null`: lucide has no icon of that name. */
const loadedIcons = new Map<string, LucideIcon | null>()

/** The lucide icon `name`, or `null` when lucide has none of that name. */
async function loadLucideIcon(name: string): Promise<LucideIcon | null> {
  lucideImports ??= import("lucide-react/dynamic").then(
    (dynamic) => dynamic.dynamicIconImports as LucideImports
  )
  let imports: LucideImports
  try {
    imports = await lucideImports
  } catch (error) {
    // A failed chunk load is tried again by the next icon.
    lucideImports = null
    throw error
  }
  const load = Object.prototype.hasOwnProperty.call(imports, name)
    ? imports[name]
    : undefined
  const icon = load ? (await load()).default : null
  loadedIcons.set(name, icon)
  return icon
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
  } else if (icon) {
    return (
      <LucideExtensionIcon
        name={icon}
        fallback={Fallback}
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

interface LoadedIcon {
  name: string
  icon: LucideIcon | null
}

/** A lucide icon by name, loaded on demand (see the module comment). */
function LucideExtensionIcon({
  name,
  fallback: Fallback,
  className,
}: {
  name: string
  fallback: LucideIcon
  className?: string
}) {
  // What this mount loaded; an icon loaded before is read from the cache.
  const [loaded, setLoaded] = useState<LoadedIcon | null>(null)
  // Whether this render drew it from the cache: one that did not loads it
  // (again from the cache, if another mount finished meanwhile).
  const cached = loadedIcons.has(name)
  useEffect(() => {
    if (cached) return
    let live = true
    loadLucideIcon(name).then(
      (icon) => {
        if (live) setLoaded({ name, icon })
      },
      (error: unknown) => {
        console.error("[Extensions] icon not loaded:", name, error)
        if (live) setLoaded({ name, icon: null })
      }
    )
    return () => {
      live = false
    }
  }, [name, cached])

  const icon = cached
    ? loadedIcons.get(name)
    : loaded?.name === name
      ? loaded.icon
      : undefined
  if (icon === undefined) {
    // Same box as a lucide icon (24×24 unless the class sizes it), so the
    // row does not shift when the icon arrives.
    return (
      <svg
        xmlns="http://www.w3.org/2000/svg"
        width={24}
        height={24}
        viewBox="0 0 24 24"
        aria-hidden="true"
        data-extension-icon="pending"
        className={cn("lucide", className)}
      />
    )
  }
  if (icon === null) {
    return (
      <Fallback
        aria-hidden="true"
        data-extension-icon="fallback"
        className={className}
      />
    )
  }
  return createElement(icon, {
    "aria-hidden": "true",
    "data-extension-icon": name,
    className,
  } as Parameters<LucideIcon>[0])
}
