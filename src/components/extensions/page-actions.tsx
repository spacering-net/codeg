"use client"

/**
 * The extension page's header actions (API 1.3,
 * `contributes.panels[].actions`): icon buttons in the window's top-right
 * chrome, left of the settings gear (`WORKBENCH_ROUTE_CHROME_ACTIONS`, on
 * the desktop corner and the mobile title bar alike), for the panel the
 * page shows, in manifest order. Only on the page, never in the workspace
 * side panel.
 *
 * - With `command`: a click runs it (no arguments), as the palette does.
 * - Without: a click sends `frame/action {id}` to the page's iframe; until
 *   its port is open (`frame/ready`) the button is disabled.
 * - The page's iframe sets each button's badge (capped at `99+`), disabled
 *   and busy state with `ui/setPageAction` (`./frame/page-actions`); busy
 *   shows a spinner in place of the icon and cannot be clicked. The state
 *   starts over with every frame.
 * - The desktop cluster keeps two slots for a page's own buttons (where the
 *   terminal and side panel toggles are on the conversations);
 *   `useExtensionPageActionsWidth` widens it for a third.
 */

import { useTranslations } from "next-intl"
import { Loader2, Puzzle } from "lucide-react"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { usePagePanel } from "@/components/extensions/extension-page"
import {
  DEFAULT_PAGE_ACTION_STATE,
  sendPageAction,
  usePageFrame,
  type PageActionState,
} from "@/components/extensions/frame/page-actions"
import { SLOT_WIDTH } from "@/components/extensions/mounts/workspace-actions"
import {
  NAV_BADGE_CLASS,
  NAV_BADGE_TONE_CLASS,
} from "@/components/extensions/nav-rows"
import { runExtensionCommand } from "@/components/extensions/run-command"
import {
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import { Button } from "@/components/ui/button"
import type { WorkbenchChromeActionsProps } from "@/components/workbench/workbench-content"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useExtensionText } from "@/lib/extensions/text"
import { cn } from "@/lib/utils"

/** The largest badge count shown as is; more reads `99+`. */
export const PAGE_ACTION_BADGE_MAX = 99

/** A badge count as the button shows it. */
export function pageActionBadgeText(count: number): string {
  return count > PAGE_ACTION_BADGE_MAX
    ? `${PAGE_ACTION_BADGE_MAX}+`
    : String(count)
}

/** The slots the desktop cluster keeps for a page route's own buttons. */
const ROUTE_SLOTS = 2

/**
 * How much wider (px at 100% zoom) the page's actions make the desktop
 * right edge cluster (`rightChromeClusterWidth`): one slot per action past
 * the two it keeps for a page's own buttons. 0 on any other route.
 */
export function useExtensionPageActionsWidth(): number {
  const route = useOptionalWorkbenchRoute()
  const enabled = useExtensionUiEnabled()
  const entry = usePagePanel()
  if (!enabled || route?.routeId !== "extension") return 0
  const count = entry?.view.panel.actions?.length ?? 0
  return Math.max(0, count - ROUTE_SLOTS) * SLOT_WIDTH
}

export function ExtensionChromeActions({
  buttonClassName,
  iconClassName,
}: WorkbenchChromeActionsProps) {
  const enabled = useExtensionUiEnabled()
  const entry = usePagePanel()
  const frame = usePageFrame(entry?.view.key ?? null)
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const t = useTranslations("extensions.U3")

  if (!enabled || !entry) return null
  const actions = entry.view.panel.actions ?? []
  if (actions.length === 0) return null
  const { extension, view } = entry
  const panelKey = view.key

  return (
    <>
      {actions.map((action) => {
        const state: PageActionState =
          frame?.states.get(action.id) ?? DEFAULT_PAGE_ACTION_STATE
        const title = text(action.title).trim() || action.id
        const command = action.command ?? null
        // A frame action needs the page's iframe connected.
        const disabled =
          state.disabled || state.busy || (command === null && frame === null)
        return (
          <Button
            key={action.id}
            variant="ghost"
            size="icon"
            className={cn(buttonClassName, "relative")}
            data-extension-page-action={action.id}
            title={title}
            aria-label={title}
            aria-busy={state.busy || undefined}
            disabled={disabled}
            onClick={() => {
              if (command !== null) {
                void runExtensionCommand(
                  { instance: extension.instance, command },
                  t("commandFailed", { name: nameOf(extension) })
                )
              } else {
                sendPageAction(panelKey, action.id)
              }
            }}
          >
            {state.busy ? (
              <Loader2
                aria-hidden="true"
                data-extension-page-action-busy=""
                className={cn(iconClassName, "animate-spin")}
              />
            ) : (
              <ExtensionIcon
                icon={action.icon}
                extension={extension}
                fallback={Puzzle}
                className={iconClassName}
              />
            )}
            {state.badge !== null ? (
              // The sidebar's count chip, on an opaque backing so the icon
              // under its corner does not show through the tint.
              <span
                aria-hidden="true"
                className="pointer-events-none absolute -end-1 -top-1 rounded-full bg-background"
              >
                <span
                  data-extension-page-action-badge=""
                  className={cn(
                    NAV_BADGE_CLASS,
                    NAV_BADGE_TONE_CLASS.attention
                  )}
                >
                  {pageActionBadgeText(state.badge)}
                </span>
              </span>
            ) : null}
          </Button>
        )
      })}
    </>
  )
}
