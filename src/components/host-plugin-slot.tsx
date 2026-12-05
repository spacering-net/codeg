"use client"

import { memo, useCallback, useEffect, useMemo, useState } from "react"
import { ChevronDown, Puzzle } from "lucide-react"
import { useTranslations } from "next-intl"
import { HostPluginSurface } from "@/components/host-plugin-surface"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useIsMobile } from "@/hooks/use-mobile"
import {
  hostPluginSessionScopeKey,
  selectPluginClientSurfaces,
  useHostPlugins,
  type HostPluginSessionContext,
  type PluginClientSurfaceSlot,
  type ResolvedPluginClientSurface,
} from "@/lib/host-plugins"
import { cn } from "@/lib/utils"

const MAX_DESKTOP_INLINE = 2

export interface HostPluginSlotProps {
  slot: PluginClientSurfaceSlot
  sessionContext: HostPluginSessionContext
  /** Disable catalog subscription while the parent view is offscreen. */
  enabled?: boolean
  className?: string
}

/**
 * Renders plugin-declared client surface triggers for a host UI slot
 * (`sessionHeader` or `composer`) and opens the selected contribution in a
 * Codeg dialog hosting `HostPluginSurface`.
 *
 * Isolation & withdrawal:
 * - Only enabled plugins declaring `client.entry` and a matching slot surface
 *   are rendered.
 * - Opening state is bound to `(hostGeneration, scopeKey)`, so switching hosts,
 *   workspaces, or sessions withdraws any open surface immediately and mounts a
 *   fresh isolated frame when opened again.
 * - Disabling or removing a plugin withdraws both its triggers and any open
 *   surface on the next catalog update.
 */
export const HostPluginSlot = memo(function HostPluginSlot({
  slot,
  sessionContext,
  enabled = true,
  className,
}: HostPluginSlotProps) {
  const t = useTranslations("HostPlugins")
  const isMobile = useIsMobile()
  const { data, hostGeneration } = useHostPlugins(enabled)

  const surfaces = useMemo(
    () => selectPluginClientSurfaces(data, slot),
    [data, slot]
  )
  const sessionScopeKey = hostPluginSessionScopeKey(sessionContext)
  const scopeKey = `${hostGeneration}:${sessionScopeKey}`
  const [opened, setOpened] = useState<{
    surfaceKey: string
    scopeKey: string
  } | null>(null)

  const activeSurface = useMemo(
    () =>
      opened && opened.scopeKey === scopeKey
        ? (surfaces.find((surface) => surface.key === opened.surfaceKey) ??
          null)
        : null,
    [opened, scopeKey, surfaces]
  )

  useEffect(() => {
    if (opened && !activeSurface) {
      setOpened(null)
    }
  }, [opened, activeSurface])

  const handleOpen = useCallback(
    (surface: ResolvedPluginClientSurface) => {
      setOpened({ surfaceKey: surface.key, scopeKey })
    },
    [scopeKey]
  )

  const handleDialogOpenChange = useCallback((nextOpen: boolean) => {
    if (!nextOpen) setOpened(null)
  }, [])

  if (surfaces.length === 0) return null

  const isHeader = slot === "sessionHeader"
  const compactMenu = isMobile && surfaces.length > 1
  const inlineSurfaces = compactMenu
    ? []
    : isMobile
      ? surfaces.slice(0, 1)
      : surfaces.slice(0, MAX_DESKTOP_INLINE)
  const overflowSurfaces = compactMenu
    ? surfaces
    : isMobile
      ? []
      : surfaces.slice(MAX_DESKTOP_INLINE)

  return (
    <div
      data-slot={`host-plugin-slot-${slot}`}
      className={cn(
        "flex min-w-0 shrink-0 items-center",
        isHeader ? "gap-1" : "gap-0.5",
        className
      )}
    >
      {inlineSurfaces.map((surface) => {
        const isActive = activeSurface?.key === surface.key
        return (
          <Button
            key={surface.key}
            type="button"
            variant="ghost"
            size={isMobile ? (isHeader ? "icon-sm" : "icon-xs") : "xs"}
            aria-label={surface.title}
            aria-haspopup="dialog"
            aria-expanded={isActive}
            title={surface.title}
            onClick={() => handleOpen(surface)}
            className={cn(
              "shrink-0 text-muted-foreground hover:text-foreground",
              isActive && "bg-accent text-accent-foreground",
              isMobile
                ? isHeader
                  ? "h-7 w-7 rounded"
                  : "size-6"
                : isHeader
                  ? "h-7 max-w-32 gap-1 px-2 text-xs"
                  : "h-6 max-w-28 gap-1 px-1.5 text-xs"
            )}
          >
            <Puzzle
              className={cn(
                "shrink-0",
                isHeader && isMobile ? "size-4" : "size-3.5"
              )}
              aria-hidden
            />
            {!isMobile && (
              <span
                data-slot="host-plugin-trigger-label"
                className={cn(
                  "min-w-0 truncate",
                  isHeader ? "@max-[28rem]:sr-only" : "@max-[22rem]:hidden"
                )}
              >
                {surface.title}
              </span>
            )}
          </Button>
        )
      })}

      {overflowSurfaces.length > 0 && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size={compactMenu ? (isHeader ? "icon-sm" : "icon-xs") : "xs"}
              aria-label={
                compactMenu ? t("pluginSurfaces") : t("morePluginSurfaces")
              }
              title={
                compactMenu ? t("pluginSurfaces") : t("morePluginSurfaces")
              }
              className={cn(
                "shrink-0 text-muted-foreground hover:text-foreground",
                compactMenu
                  ? isHeader
                    ? "h-7 w-7 rounded"
                    : "size-6"
                  : isHeader
                    ? "h-7 gap-0.5 px-1.5 text-xs"
                    : "h-6 gap-0.5 px-1.5 text-xs"
              )}
            >
              <Puzzle
                className={cn(
                  "shrink-0",
                  isHeader && compactMenu ? "size-4" : "size-3.5"
                )}
                aria-hidden
              />
              {!compactMenu && (
                <>
                  <span className="tabular-nums">
                    +{overflowSurfaces.length}
                  </span>
                  <ChevronDown className="size-3 shrink-0" aria-hidden />
                </>
              )}
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align={isHeader ? "end" : "start"}
            side={isHeader ? "bottom" : "top"}
            className="min-w-44 max-w-[min(18rem,calc(100vw-1rem))]"
          >
            {overflowSurfaces.map((surface) => (
              <DropdownMenuItem
                key={surface.key}
                onSelect={() => handleOpen(surface)}
                className="flex items-center gap-2"
              >
                <Puzzle
                  className="size-3.5 shrink-0 text-muted-foreground"
                  aria-hidden
                />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-sm">{surface.title}</div>
                  <div className="truncate text-xs text-muted-foreground">
                    {surface.pluginName}
                  </div>
                </div>
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
      )}

      {activeSurface && (
        <Dialog open onOpenChange={handleDialogOpenChange}>
          <DialogContent
            className="max-w-2xl gap-3 p-4 sm:gap-4 sm:p-6"
            onKeyDown={(event) => event.stopPropagation()}
          >
            <DialogHeader>
              <DialogTitle className="break-words">
                {activeSurface.title}
              </DialogTitle>
              <DialogDescription className="break-words text-xs">
                {activeSurface.pluginName}
              </DialogDescription>
            </DialogHeader>
            <HostPluginSurface
              key={`${activeSurface.key}:${scopeKey}`}
              pluginId={activeSurface.pluginId}
              title={activeSurface.title}
              className="h-[min(24rem,60dvh)] sm:h-96"
              context={{
                type: "clientSurface",
                slot,
                id: activeSurface.id,
                ...sessionContext,
              }}
            />
          </DialogContent>
        </Dialog>
      )}
    </div>
  )
})
