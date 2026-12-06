"use client"

import { memo, useCallback, useEffect, useRef, useState } from "react"
import {
  DEFAULT_PLUGIN_MAX_HEIGHT,
  DEFAULT_PLUGIN_MIN_HEIGHT,
  HostPluginSurface,
  type HostPluginSurfaceProps,
} from "@/components/host-plugin-surface"
import { cn } from "@/lib/utils"

const DEFAULT_PLACEHOLDER_HEIGHT_PX = 120
const LAZY_ROOT_MARGIN = "240px"

export interface LazyPluginTimelineSurfaceProps extends Omit<
  HostPluginSurfaceProps,
  "onHeightChange"
> {
  /** Initial placeholder height (px) before the plugin reports its first resize. */
  defaultPlaceholderHeight?: number
}

/**
 * P1-6 offscreen lazy-mount wrapper for plugin timeline surfaces:
 * - When `IntersectionObserver` is available, mounts the sandboxed `<iframe>`
 *   only while within `240px` of the viewport and unmounts offscreen cards into
 *   a height-preserving skeleton placeholder (avoiding dozens of resident
 *   iframes in long conversations).
 * - Uses Wave 0B `autoResize` (`[48, 480]` px) instead of fixed `h-44` sizing
 *   so cards adapt cleanly without nested scrollbars.
 */
export const LazyPluginTimelineSurface = memo(
  function LazyPluginTimelineSurface({
    autoResize = true,
    minHeight = DEFAULT_PLUGIN_MIN_HEIGHT,
    maxHeight = DEFAULT_PLUGIN_MAX_HEIGHT,
    defaultPlaceholderHeight = DEFAULT_PLACEHOLDER_HEIGHT_PX,
    className,
    ...surfaceProps
  }: LazyPluginTimelineSurfaceProps) {
    const containerRef = useRef<HTMLDivElement>(null)
    const supportsIntersectionObserver =
      typeof IntersectionObserver === "function"
    const [isNearViewport, setIsNearViewport] = useState(
      () => !supportsIntersectionObserver
    )
    const [lastMeasuredHeight, setLastMeasuredHeight] = useState<number>(
      defaultPlaceholderHeight
    )

    useEffect(() => {
      if (typeof IntersectionObserver !== "function") {
        setIsNearViewport(true)
        return
      }
      const el = containerRef.current
      if (!el) return
      const observer = new IntersectionObserver(
        (entries) => {
          const entry = entries[entries.length - 1]
          if (!entry) return
          setIsNearViewport(entry.isIntersecting)
        },
        { rootMargin: LAZY_ROOT_MARGIN }
      )
      observer.observe(el)
      return () => {
        observer.disconnect()
      }
    }, [])

    const handleHeightChange = useCallback((height: number) => {
      if (Number.isFinite(height) && height > 0) {
        setLastMeasuredHeight(height)
      }
    }, [])

    return (
      <div
        ref={containerRef}
        data-slot="plugin-timeline-surface-host"
        className="w-full"
      >
        {isNearViewport ? (
          <HostPluginSurface
            {...surfaceProps}
            autoResize={autoResize}
            minHeight={minHeight}
            maxHeight={maxHeight}
            onHeightChange={handleHeightChange}
            className={cn(
              "min-h-12 rounded-none border-0",
              !autoResize && "h-44",
              className
            )}
          />
        ) : (
          <div
            data-slot="plugin-timeline-placeholder"
            aria-hidden
            style={{ height: `${lastMeasuredHeight}px` }}
            className="w-full animate-pulse bg-muted/20"
          />
        )}
      </div>
    )
  }
)

LazyPluginTimelineSurface.displayName = "LazyPluginTimelineSurface"
