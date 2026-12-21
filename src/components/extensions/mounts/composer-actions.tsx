"use client"

/**
 * Extension buttons next to the message input (plan §8.5
 * `composerActions`, phase two): insert text, a one-level menu, run a
 * command, open a panel.
 *
 * Owner after K2: B1. K2 put `<ExtensionComposerActions>` after the session
 * settings picker in `message-input.tsx`'s toolbar.
 *
 * Each extension shows at most its first four (the contract's limit). The
 * toolbar keeps one row: the first {@link MAX_INLINE_COMPOSER_ACTIONS} are
 * icon buttons, the rest (and, on a phone or an input on its one line, all of
 * them) go into one "extension actions" menu.
 */

import { useMemo } from "react"
import { useTranslations } from "next-intl"
import { Blocks, Puzzle } from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { runExtensionCommand } from "@/components/extensions/run-command"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import {
  mountsOf,
  useMountContext,
  useOpenExtensionPanel,
} from "@/components/extensions/mounts/slash-commands"
import { useIsMobile } from "@/hooks/use-mobile"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ComposerActionContribution,
  ComposerMenuItem,
  ExtensionContributions,
  MountAction,
} from "@/lib/extensions/types.gen"

/** The most buttons one extension may declare (the contract's
 *  `MAX_COMPOSER_ACTIONS`). */
export const MAX_EXTENSION_COMPOSER_ACTIONS = 4
/** The most items one button's menu may hold (`MAX_COMPOSER_MENU_ITEMS`). */
const MAX_MENU_ITEMS = 16
/** How many buttons the toolbar shows before the rest go into one menu. */
export const MAX_INLINE_COMPOSER_ACTIONS = 4

export interface ExtensionComposerActionsProps {
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** Whether the input is disabled. */
  disabled: boolean
  /** Inserts text at the caret (an action's `insertText`). B1 wires it. */
  onInsertText?: (text: string) => void
  /** All of them in the one menu, as on a phone: the input is on its one
   *  line, where the text needs the room. */
  collapsed?: boolean
}

interface ActionEntry {
  key: string
  extension: ExtensionContributions
  action: ComposerActionContribution
  /** The action's menu, cut to the limit (empty for a plain button). */
  menu: ComposerMenuItem[]
}

/** The extensions' composer buttons. */
export function ExtensionComposerActions({
  conversationId,
  folderPath,
  disabled,
  onInsertText,
  collapsed = false,
}: ExtensionComposerActionsProps) {
  const extensions = useEnabledExtensions()
  const isMobile = useIsMobile()
  const allInMenu = collapsed || isMobile
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const t = useTranslations("extensions.B1")
  const openPanel = useOpenExtensionPanel()
  const context = useMountContext(conversationId, folderPath)

  const entries = useMemo(() => {
    if (!extensions) return []
    const list: ActionEntry[] = []
    for (const extension of extensions.values()) {
      const declared = mountsOf(extension)?.composerActions ?? []
      for (const action of declared.slice(0, MAX_EXTENSION_COMPOSER_ACTIONS)) {
        const menu = (action.menu ?? []).slice(0, MAX_MENU_ITEMS)
        // Exactly one of `action` and `menu` (the manifest check's rule).
        if (!action.action && menu.length === 0) continue
        list.push({
          key: `${extension.instance}/${action.id}`,
          extension,
          action,
          menu,
        })
      }
    }
    return list
  }, [extensions])

  if (entries.length === 0) return null

  const run = (extension: ExtensionContributions, action: MountAction) => {
    const extensionName = nameOf(extension)
    if (action.insertText != null) {
      onInsertText?.(action.insertText)
      return
    }
    if (action.command != null) {
      // Without `args`, the mount point's context is the command's `args`.
      void runExtensionCommand(
        {
          instance: extension.instance,
          command: action.command,
          args: action.args ?? context,
        },
        t("commandFailed", { extension: extensionName })
      )
      return
    }
    if (action.panel != null) {
      const folderId =
        context.folderId == null ? null : Number(context.folderId)
      if (!openPanel(extension.instance, action.panel, { folderId })) {
        toast.error(t("panelUnavailable", { extension: extensionName }))
      }
    }
  }

  const inline = allInMenu ? [] : entries.slice(0, MAX_INLINE_COMPOSER_ACTIONS)
  const overflow = allInMenu
    ? entries
    : entries.slice(MAX_INLINE_COMPOSER_ACTIONS)

  const iconOf = (entry: ActionEntry) => (
    <ExtensionIcon
      icon={entry.action.icon}
      extension={entry.extension}
      fallback={Puzzle}
      className="size-4"
    />
  )

  return (
    <div
      data-extension-composer-actions=""
      className="flex min-w-0 shrink-0 flex-nowrap items-end gap-1"
    >
      {inline.map((entry) => {
        const label = text(entry.action.title)
        const action = entry.action.action
        if (action && entry.menu.length === 0) {
          return (
            <Button
              key={entry.key}
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={disabled}
              aria-label={label}
              title={label}
              data-extension-composer-action={entry.key}
              className="shrink-0 text-muted-foreground"
              onClick={() => run(entry.extension, action)}
            >
              {iconOf(entry)}
            </Button>
          )
        }
        return (
          <DropdownMenu key={entry.key}>
            <DropdownMenuTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                disabled={disabled}
                aria-label={label}
                title={label}
                data-extension-composer-action={entry.key}
                className="shrink-0 text-muted-foreground"
              >
                {iconOf(entry)}
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent side="top" align="start" className="min-w-44">
              {entry.menu.map((item) => (
                <DropdownMenuItem
                  key={item.id}
                  onClick={() => run(entry.extension, item.action)}
                >
                  <span className="truncate">{text(item.title)}</span>
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        )
      })}
      {overflow.length > 0 ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={disabled}
              aria-label={t("moreActions")}
              title={t("moreActions")}
              data-extension-composer-overflow=""
              className="shrink-0 text-muted-foreground"
            >
              <Blocks className="size-4" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent side="top" align="start" className="min-w-48">
            {overflow.map((entry) => {
              const label = text(entry.action.title)
              const action = entry.action.action
              if (action && entry.menu.length === 0) {
                return (
                  <DropdownMenuItem
                    key={entry.key}
                    onClick={() => run(entry.extension, action)}
                  >
                    {iconOf(entry)}
                    <span className="truncate">{label}</span>
                  </DropdownMenuItem>
                )
              }
              return (
                <DropdownMenuSub key={entry.key}>
                  <DropdownMenuSubTrigger>
                    {iconOf(entry)}
                    <span className="truncate">{label}</span>
                  </DropdownMenuSubTrigger>
                  <DropdownMenuSubContent className="min-w-44">
                    {entry.menu.map((item) => (
                      <DropdownMenuItem
                        key={item.id}
                        onClick={() => run(entry.extension, item.action)}
                      >
                        <span className="truncate">{text(item.title)}</span>
                      </DropdownMenuItem>
                    ))}
                  </DropdownMenuSubContent>
                </DropdownMenuSub>
              )
            })}
          </DropdownMenuContent>
        </DropdownMenu>
      ) : null}
    </div>
  )
}
