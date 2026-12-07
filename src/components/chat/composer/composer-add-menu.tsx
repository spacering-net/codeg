"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  Command,
  FileStack,
  FlaskConical,
  FolderSearch,
  Globe,
  Lock,
  MessageSquarePlus,
  MessageSquareText,
  Paperclip,
  Plus,
  Search,
  Sparkles,
  Upload,
} from "lucide-react"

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
import { DropdownRadioItemContent } from "@/components/chat/dropdown-radio-item-content"
import { rankByTextMatch } from "@/lib/fuzzy-text-match"
import { isImeCompositionKey } from "@/lib/ime-composition"
import { cn } from "@/lib/utils"
import type { AvailableCommandInfo } from "@/lib/types"

import {
  commandInputHint,
  commandInvocationToken,
} from "@/components/chat/composer/invocation-reference"
import type { ComposerAttachments } from "@/components/chat/composer/use-composer-attachments"
import type { ComposerShortcuts } from "@/components/chat/composer/use-composer-shortcuts"

import {
  ComposerBrowserSection,
  useComposerBrowserHandoff,
  type ComposerBrowserTarget,
} from "./composer-browser-menu"

const NO_COMMANDS: AvailableCommandInfo[] = []

/** The submenu geometry every list in this menu shares. */
const SUBMENU_STYLE = {
  maxWidth: "min(20rem, calc(100vw - 1rem))",
  maxHeight: "min(32rem, var(--radix-dropdown-menu-content-available-height))",
} as const

export interface ComposerAddMenuProps {
  disabled?: boolean
  /** File/image attachment entries. Omit to drop the attach section entirely
   *  (a surface whose target can't receive files). */
  attachments?: Pick<
    ComposerAttachments,
    | "showNativePaperclip"
    | "handlePickFiles"
    | "handleUploadLocalFiles"
    | "setServerFilePickerOpen"
  > | null
  /** Quick messages and the skill families. Omitted with `attachOnly`. */
  shortcuts?: ComposerShortcuts | null
  /** The agent's own `/` commands (from a live session or a transient probe). */
  slashCommands?: AvailableCommandInfo[]
  /** Attachments only: no quick messages, slash commands or skills (a
   *  surface whose messages must not carry the agent's own commands). */
  attachOnly?: boolean
  /** Where a page from the built-in browser is delivered, when this composer
   *  can take one. Omitted (the board's boxes, a surface with no browser)
   *  drops the Browser section entirely. */
  browserTarget?: ComposerBrowserTarget | null
  /** What "Open browser tab" does, where the surface showing this box has a
   *  browser of its own (the assistant's page, whose column takes a page)
   *  rather than the workspace's: the page opens there, so the row never
   *  sends anyone to another conversation. Omitted, the workspace's own
   *  placement decides, as before. */
  onOpenBrowser?: () => void
  /** Open the live-feedback dialog. Conversation-only; omitted elsewhere. */
  onAddFeedback?: () => void
  feedbackAddDisabled?: boolean
  triggerClassName?: string
}

/**
 * The composer's "+" menu — attach files, insert a saved quick message, pick a
 * slash command, or drop in one of the bundled skill families.
 *
 * One component for every composer in the app (conversation, and the to-do task
 * new/edit + follow-up + restart boxes) so the shortcuts a user learns in chat
 * are the same ones on the board, down to the wording: every label here reads
 * from the conversation composer's own message namespace.
 */
export function ComposerAddMenu({
  disabled = false,
  attachments = null,
  shortcuts: shortcutsProp = null,
  slashCommands = NO_COMMANDS,
  attachOnly = false,
  browserTarget = null,
  onOpenBrowser,
  onAddFeedback,
  feedbackAddDisabled,
  triggerClassName,
}: ComposerAddMenuProps) {
  const shortcuts = attachOnly ? null : shortcutsProp
  const t = useTranslations("Folder.chat.messageInput")
  const tHandoff = useTranslations("Browser.handoff")
  const tStatus = useTranslations("Folder.statusBar.quickActions")
  // The hand-off itself lives here, not in the section: the menu closes on the
  // click that arms a pick, and this component stays mounted with the box, so
  // the "+" is still there to say a pick is armed (and to end it).
  const browser = useComposerBrowserHandoff(browserTarget)
  const browserPicking = browser.picking
  const [slashOpen, setSlashOpen] = useState(false)
  const [slashSearch, setSlashSearch] = useState("")
  const slashInputRef = useRef<HTMLInputElement>(null)

  const filteredSlashCommands = useMemo(
    () =>
      rankByTextMatch(
        slashSearch,
        slashCommands,
        (cmd) => cmd.name,
        (cmd) => cmd.description
      ),
    [slashCommands, slashSearch]
  )

  const handleSlashOpenChange = useCallback((open: boolean) => {
    setSlashOpen(open)
    if (!open) setSlashSearch("")
  }, [])

  useEffect(() => {
    if (!slashOpen) return
    const raf = requestAnimationFrame(() => {
      slashInputRef.current?.focus()
    })
    return () => cancelAnimationFrame(raf)
  }, [slashOpen])

  const handleOpenChange = useCallback(
    (open: boolean) => {
      if (!open) return
      // The editor keeps its selection while the menu is open, so a quick
      // message inserts back at the same caret without tracking an offset.
      shortcuts?.refreshQuickMessages()
    },
    [shortcuts]
  )

  return (
    <DropdownMenu onOpenChange={handleOpenChange}>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          disabled={disabled}
          variant="ghost"
          // `icon-sm` (32px): the same square as the composer's send button.
          size="icon-sm"
          className={cn(
            "relative shrink-0 text-muted-foreground",
            triggerClassName
          )}
          title={browserPicking ? tHandoff("pickingHint") : t("addActions")}
          aria-label={
            browserPicking ? tHandoff("pickingCancel") : t("addActions")
          }
        >
          <Plus className="size-4" />
          {/* A pick is armed on the page: the menu that armed it is closed,
              and this is what says so until the person picks or stops. */}
          {browserPicking ? (
            <span
              aria-hidden
              className="absolute end-0.5 top-0.5 h-1.5 w-1.5 rounded-full bg-violet-500"
            />
          ) : null}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" className="min-w-56 w-auto">
        {attachments ? (
          attachments.showNativePaperclip ? (
            <DropdownMenuItem
              onClick={() => {
                attachments.handlePickFiles().catch((error) => {
                  console.error(
                    "[ComposerAddMenu] pick files from menu failed:",
                    error
                  )
                })
              }}
            >
              <Paperclip className="size-4" />
              {t("attachFiles")}
            </DropdownMenuItem>
          ) : (
            <>
              <DropdownMenuItem
                onClick={() => {
                  attachments.handleUploadLocalFiles().catch((error) => {
                    console.error(
                      "[ComposerAddMenu] upload local files failed:",
                      error
                    )
                  })
                }}
              >
                <Upload className="size-4" />
                {t("attachLocalUpload")}
              </DropdownMenuItem>
              <DropdownMenuItem
                onClick={() => attachments.setServerFilePickerOpen(true)}
              >
                <FolderSearch className="size-4" />
                {t("attachServerFile")}
              </DropdownMenuItem>
            </>
          )
        ) : null}
        {browserTarget &&
        browser.available &&
        (onOpenBrowser || browser.placement) ? (
          // One click, at the top level: the browser is a thing people look for
          // by name, and it is useless hidden behind a submenu whose trigger
          // reads like a noun ("Browser tab") rather than an action.
          <DropdownMenuItem
            onSelect={() =>
              onOpenBrowser ? onOpenBrowser() : browser.openTab()
            }
          >
            <Globe className="size-4" />
            {tStatus("browserTab")}
          </DropdownMenuItem>
        ) : null}
        {browserTarget && browser.available ? (
          <ComposerBrowserSection
            browser={browser}
            submenuStyle={SUBMENU_STYLE}
          />
        ) : null}
        {shortcuts ? (
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>
              <MessageSquareText className="size-4" />
              {t("quickMessages")}
            </DropdownMenuSubTrigger>
            <DropdownMenuSubContent
              className="min-w-40 overflow-y-auto"
              style={SUBMENU_STYLE}
            >
              {shortcuts.quickMessagesLoading &&
              shortcuts.quickMessages.length === 0 ? (
                <div className="px-3 py-4 text-center text-xs text-muted-foreground">
                  {t("quickMessagesLoading")}
                </div>
              ) : shortcuts.quickMessages.length === 0 ? (
                <div className="px-3 py-4 text-center text-xs text-muted-foreground">
                  {t("quickMessagesEmpty")}
                </div>
              ) : (
                shortcuts.quickMessages.map((message) => (
                  <DropdownMenuItem
                    key={message.id}
                    onClick={() => shortcuts.insertQuickMessage(message)}
                  >
                    <span className="truncate">
                      {message.title || (
                        <span className="italic text-muted-foreground">
                          {t("quickMessageUntitled")}
                        </span>
                      )}
                    </span>
                  </DropdownMenuItem>
                ))
              )}
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        ) : null}
        {onAddFeedback && !attachOnly && (
          <DropdownMenuItem
            disabled={feedbackAddDisabled}
            onClick={onAddFeedback}
            title={
              feedbackAddDisabled ? t("liveFeedbackDisabledHint") : undefined
            }
          >
            <MessageSquarePlus className="size-4" />
            {t("liveFeedback")}
          </DropdownMenuItem>
        )}
        {shortcuts ? (
          <DropdownMenuSub
            open={slashOpen}
            onOpenChange={handleSlashOpenChange}
          >
            <DropdownMenuSubTrigger disabled={slashCommands.length === 0}>
              <Command className="size-4" />
              {t("slashCommands")}
            </DropdownMenuSubTrigger>
            <DropdownMenuSubContent
              className="flex min-w-72 flex-col overflow-hidden p-0"
              style={SUBMENU_STYLE}
            >
              <div className="flex shrink-0 items-center gap-2 border-b border-border/60 px-3 py-2">
                <Search className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                <input
                  ref={slashInputRef}
                  type="text"
                  role="searchbox"
                  aria-label={t("slashSearchPlaceholder")}
                  value={slashSearch}
                  onChange={(e) => setSlashSearch(e.target.value)}
                  onKeyDown={(e) => {
                    // Arrow/Enter belong to the IME while a CJK candidate is up,
                    // not to this command list.
                    if (isImeCompositionKey(e)) return
                    if (e.key === "ArrowDown") {
                      e.preventDefault()
                      const container = e.currentTarget.closest(
                        '[data-slot="dropdown-menu-sub-content"]'
                      )
                      const firstItem =
                        container?.querySelector<HTMLElement>(
                          '[role="menuitem"]'
                        )
                      firstItem?.focus()
                      return
                    }
                    if (e.key === "Enter") {
                      e.preventDefault()
                      const first = filteredSlashCommands[0]
                      if (first) {
                        shortcuts.insertSlashCommand(first)
                        setSlashOpen(false)
                      }
                      return
                    }
                    if (e.key === "Escape" || e.key === "Tab") return
                    // Prevent radix DropdownMenu's built-in typeahead from
                    // hijacking letter keys while the user is typing.
                    e.stopPropagation()
                  }}
                  placeholder={t("slashSearchPlaceholder")}
                  className="flex-1 bg-transparent text-sm outline-none placeholder:text-muted-foreground"
                  autoComplete="off"
                  spellCheck={false}
                />
              </div>
              <div className="flex-1 overflow-y-auto p-1">
                {filteredSlashCommands.length === 0 ? (
                  <div className="px-3 py-6 text-center text-xs text-muted-foreground">
                    {t("slashSearchEmpty")}
                  </div>
                ) : (
                  filteredSlashCommands.map((cmd) => (
                    <DropdownMenuItem
                      key={cmd.name}
                      onClick={() => shortcuts.insertSlashCommand(cmd)}
                      // Radix focuses the item on pointermove, which fires while
                      // scrolling (items slide under the cursor) and steals focus
                      // from the search input. Short-circuit that default with
                      // preventDefault so the search keeps focus until the user
                      // explicitly clicks.
                      onPointerMove={(e) => e.preventDefault()}
                      onPointerLeave={(e) => e.preventDefault()}
                      className="hover:bg-accent hover:text-accent-foreground"
                    >
                      <DropdownRadioItemContent
                        label={commandInvocationToken(cmd.name)}
                        hint={commandInputHint(cmd)}
                        description={cmd.description}
                      />
                    </DropdownMenuItem>
                  ))
                )}
              </div>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        ) : null}
        {/* A custom-dir pi can't have skills managed by codeg's default-dir
            store, so hide these shortcuts instead of offering ones that lock
            with a Settings path the Experts/Office matrices also hide for this
            agent. */}
        {shortcuts?.skillManagementSupported && (
          <>
            <DropdownMenuSub>
              <DropdownMenuSubTrigger disabled={shortcuts.experts.length === 0}>
                <Sparkles className="size-4" />
                {t("experts")}
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent
                className="min-w-44 overflow-y-auto"
                style={SUBMENU_STYLE}
              >
                {shortcuts.experts.map((item) => {
                  const Icon = shortcuts.getExpertIcon(item.metadata.icon)
                  return (
                    <DropdownMenuItem
                      key={item.metadata.id}
                      onClick={() => shortcuts.insertExpert(item)}
                    >
                      <Icon className="size-4" />
                      <span className="flex-1 truncate">
                        {shortcuts.expertLabel(item)}
                      </span>
                      {shortcuts.isSkillLocked(item.metadata.id) && (
                        <Lock className="ml-auto size-3.5 shrink-0 text-muted-foreground/70" />
                      )}
                    </DropdownMenuItem>
                  )
                })}
              </DropdownMenuSubContent>
            </DropdownMenuSub>
            <DropdownMenuSub>
              <DropdownMenuSubTrigger>
                <FileStack className="size-4" />
                {t("office")}
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent
                className="min-w-44 overflow-y-auto"
                style={SUBMENU_STYLE}
              >
                {shortcuts.officeActions.map((action) => {
                  const Icon = action.icon
                  return (
                    <DropdownMenuItem
                      key={action.id}
                      onClick={() => shortcuts.insertOffice(action)}
                    >
                      <Icon className="size-4" />
                      <span className="flex-1 truncate">
                        {shortcuts.officeLabel(action)}
                      </span>
                      {shortcuts.isSkillLocked(action.skillId) && (
                        <Lock className="ml-auto size-3.5 shrink-0 text-muted-foreground/70" />
                      )}
                    </DropdownMenuItem>
                  )
                })}
              </DropdownMenuSubContent>
            </DropdownMenuSub>
            <DropdownMenuSub>
              <DropdownMenuSubTrigger disabled={shortcuts.science.length === 0}>
                <FlaskConical className="size-4" />
                {t("research")}
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent
                className="min-w-44 overflow-y-auto"
                style={SUBMENU_STYLE}
              >
                {shortcuts.science.map((item) => {
                  const Icon = shortcuts.getScienceIcon(item.metadata.icon)
                  return (
                    <DropdownMenuItem
                      key={item.metadata.id}
                      onClick={() => shortcuts.insertScience(item)}
                    >
                      <Icon className="size-4" />
                      <span className="flex-1 truncate">
                        {shortcuts.scienceLabel(item)}
                      </span>
                      {shortcuts.isSkillLocked(item.metadata.id) && (
                        <Lock className="ml-auto size-3.5 shrink-0 text-muted-foreground/70" />
                      )}
                    </DropdownMenuItem>
                  )
                })}
              </DropdownMenuSubContent>
            </DropdownMenuSub>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
