"use client"

/**
 * Extension views of the sidebar (plan §8.5 `sidebarViews`, phase two): an
 * extra entry in the sidebar's view switch whose content is one of the
 * extension's panels.
 *
 * Owner after K2: B4. K2 put `<ExtensionSidebarViewItems>` first in the
 * sidebar's view options menu and wrapped the list body: while
 * `useActiveExtensionSidebarView()` names a view, `<ExtensionSidebarView>`
 * replaces the conversation list.
 *
 * - The choice is the view's key `ext:<instance>:<view>` (not its panel's),
 *   stored on this device (`loadExtensionSidebarView`). Each window reads it
 *   once and then keeps its own copy in memory: choosing in one window does
 *   not switch the others.
 * - While the chosen view's extension is away (disabled, reloading,
 *   uninstalled, extensions off) the sidebar shows the conversation list and
 *   the choice stays; the view comes back with the extension. Only choosing
 *   "Conversations" clears it.
 * - No extension declares a view: the menu has no view group at all.
 */

import { useMemo, useSyncExternalStore } from "react"
import { MessagesSquare, Puzzle } from "lucide-react"
import { useTranslations } from "next-intl"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import {
  ExtensionPanelShownProvider,
  useExtensionPanelContext,
} from "@/components/extensions/panel-context"
import { ExtensionPanelHost } from "@/components/extensions/panel-host"
import {
  useEnabledExtensions,
  nameHint,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import {
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
} from "@/components/ui/dropdown-menu"
import {
  formatExtensionKey,
  formatPanelKey,
  isExtensionKey,
  parseExtensionKey,
} from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ActivationId,
  ExtensionContributions,
  InstanceId,
  MountDeclarations,
  PanelKey,
  SidebarViewContribution,
} from "@/lib/extensions/types.gen"
import {
  loadExtensionSidebarView,
  saveExtensionSidebarView,
} from "@/lib/sidebar-view-mode-storage"
import {
  selectExtensionList,
  selectPanel,
  useExtensionsStore,
} from "@/stores/extensions-store"

/** The radio value of the conversation list (never an `ext:` key). */
export const DEFAULT_SIDEBAR_VIEW = "conversations"

/** `codeg_extension::manifest::mounts::MAX_SIDEBAR_VIEWS`: the manifest check
 *  already holds an extension to it; the menu holds it again. */
const MAX_SIDEBAR_VIEWS = 2

// ---------------------------------------------------------------------------
// This window's choice: read from storage once, then kept in memory.
// ---------------------------------------------------------------------------

/** `undefined`: not read yet. */
let windowChoice: string | null | undefined
const choiceListeners = new Set<() => void>()

function readChoice(): string | null {
  if (windowChoice === undefined) windowChoice = loadExtensionSidebarView()
  return windowChoice
}

function serverChoice(): string | null {
  return null
}

function subscribeChoice(listener: () => void): () => void {
  choiceListeners.add(listener)
  return () => {
    choiceListeners.delete(listener)
  }
}

/** Choose a view (`null`: the conversation list) for this window and store
 *  it for the next window that opens. */
function chooseView(key: string | null): void {
  const next = key !== null && isExtensionKey(key) ? key : null
  saveExtensionSidebarView(next)
  if (next === windowChoice) return
  windowChoice = next
  for (const listener of [...choiceListeners]) listener()
}

/** This window's chosen view key, kept even while its extension is away. */
function useSidebarViewChoice(): string | null {
  return useSyncExternalStore(subscribeChoice, readChoice, serverChoice)
}

/** Forget this window's in-memory choice so the next read loads storage
 *  again (tests). */
export function resetExtensionSidebarViewChoice(): void {
  windowChoice = undefined
}

// ---------------------------------------------------------------------------
// The views the snapshot offers.
// ---------------------------------------------------------------------------

/** The phase-two mount declarations of one extension. `ExtensionContributions`
 *  carries them as `mounts` (absent when the extension declares none); the
 *  widening keeps this compiling before and after `types.gen.ts` is
 *  regenerated with the field (CP2.0). */
function mountsOf(extension: ExtensionContributions): MountDeclarations | null {
  return (
    (
      extension as ExtensionContributions & {
        mounts?: MountDeclarations | null
      }
    ).mounts ?? null
  )
}

/** Whether the extension's contributions are its current activation's (the
 *  activation table drops a disabled extension before the refetched snapshot
 *  does). */
function isLive(
  activations: ReadonlyMap<InstanceId, ActivationId | null>,
  extension: ExtensionContributions
): boolean {
  return (activations.get(extension.instance) ?? null) === extension.activation
}

/** One extension sidebar view the menu can offer. */
export interface ExtensionSidebarViewEntry {
  /** The choice: `ext:<instance>:<view>`. */
  key: string
  /** The panel it shows. */
  panelKey: PanelKey
  extension: ExtensionContributions
  view: SidebarViewContribution
}

/**
 * The sidebar views of the live extensions, in the selectors' order (by
 * extension id), then in declaration order; a view whose panel the snapshot
 * does not carry is left out.
 */
export function selectSidebarViews(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  activations: ReadonlyMap<InstanceId, ActivationId | null>
): ExtensionSidebarViewEntry[] {
  return selectExtensionList(extensions).flatMap((extension) => {
    if (!isLive(activations, extension)) return []
    const views = mountsOf(extension)?.sidebarViews ?? []
    return views.slice(0, MAX_SIDEBAR_VIEWS).flatMap((view) => {
      const panelKey = formatPanelKey(extension.instance, view.panel)
      if (!selectPanel(extensions, panelKey)) return []
      return [
        {
          key: formatExtensionKey(extension.instance, view.id),
          panelKey,
          extension,
          view,
        },
      ]
    })
  })
}

/** The panel of the chosen view when its extension offers it now, else
 *  `null`. */
function resolveChosenPanel(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  activations: ReadonlyMap<InstanceId, ActivationId | null>,
  choice: string
): PanelKey | null {
  const parts = parseExtensionKey(choice)
  if (!parts) return null
  const extension = extensions.get(parts.instance)
  if (!extension || !isLive(activations, extension)) return null
  const views = (mountsOf(extension)?.sidebarViews ?? []).slice(
    0,
    MAX_SIDEBAR_VIEWS
  )
  const view = views.find((candidate) => candidate.id === parts.id)
  if (!view) return null
  const panelKey = formatPanelKey(extension.instance, view.panel)
  return selectPanel(extensions, panelKey) ? panelKey : null
}

/** The sidebar view an extension contributes that is showing, if any. */
export function useActiveExtensionSidebarView(): PanelKey | null {
  const choice = useSidebarViewChoice()
  // A string or null: the caller re-renders only when the shown view
  // changes, not on every contribution delta.
  return useExtensionsStore((state) =>
    state.enabled && choice !== null
      ? resolveChosenPanel(state.extensions, state.activations, choice)
      : null
  )
}

const NO_VIEWS: readonly ExtensionSidebarViewEntry[] = []

/** The view switch's entries ("Conversations" and the extensions' views). */
export function ExtensionSidebarViewItems() {
  // One store read, gated on the switch (see `useEnabledExtensions`).
  const extensions = useEnabledExtensions()
  const activations = useExtensionsStore((state) =>
    state.enabled ? state.activations : null
  )
  const entries = useMemo(
    () =>
      extensions && activations
        ? selectSidebarViews(extensions, activations)
        : NO_VIEWS,
    [extensions, activations]
  )
  if (entries.length === 0) return null
  return <SidebarViewItems entries={entries} />
}

function SidebarViewItems({
  entries,
}: {
  entries: readonly ExtensionSidebarViewEntry[]
}) {
  const t = useTranslations("extensions.B4")
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const choice = useSidebarViewChoice()
  // A choice whose extension is away reads as the conversation list (which
  // is what shows), but stays stored.
  const value =
    choice !== null && entries.some((entry) => entry.key === choice)
      ? choice
      : DEFAULT_SIDEBAR_VIEW
  return (
    <>
      <DropdownMenuLabel>{t("view.heading")}</DropdownMenuLabel>
      <DropdownMenuRadioGroup
        value={value}
        onValueChange={(next) =>
          chooseView(next === DEFAULT_SIDEBAR_VIEW ? null : next)
        }
      >
        <DropdownMenuRadioItem
          value={DEFAULT_SIDEBAR_VIEW}
          // A settings panel: choosing keeps it open.
          onSelect={(event) => event.preventDefault()}
        >
          <MessagesSquare className="text-muted-foreground" />
          {t("view.conversations")}
        </DropdownMenuRadioItem>
        {entries.map((entry) => {
          const title = text(entry.view.title).trim() || entry.view.id
          const name = nameHint(nameOf(entry.extension), title)
          return (
            <DropdownMenuRadioItem
              key={entry.key}
              value={entry.key}
              data-extension-sidebar-view={entry.key}
              onSelect={(event) => event.preventDefault()}
            >
              <ExtensionIcon
                icon={entry.view.icon}
                extension={entry.extension}
                fallback={Puzzle}
                className="size-4 text-muted-foreground"
              />
              {/* The title comes first: beside the extension's name it keeps
                  its own width (up to most of the row) and the name takes
                  what is left, cut short before the title is. */}
              <span
                className={
                  name !== null
                    ? "max-w-[70%] min-w-0 shrink-0 truncate"
                    : "min-w-0 truncate"
                }
                title={title}
              >
                {title}
              </span>
              {name !== null ? (
                <span
                  className="min-w-0 flex-1 truncate ps-3 text-end text-xs text-muted-foreground"
                  title={name}
                >
                  {name}
                </span>
              ) : null}
            </DropdownMenuRadioItem>
          )
        })}
      </DropdownMenuRadioGroup>
      <DropdownMenuSeparator />
    </>
  )
}

export interface ExtensionSidebarViewProps {
  /** The panel the view shows. */
  panelKey: PanelKey
}

/** An extension view as the sidebar's content. */
export function ExtensionSidebarView({ panelKey }: ExtensionSidebarViewProps) {
  const enabled = useExtensionUiEnabled()
  if (!enabled) return null
  return <SidebarViewBody panelKey={panelKey} />
}

// The window context hooks only run while a view shows. A view that shows
// is on screen: the aux tabs' rule (`workspace` panels act while the aux
// tab of their key is the active one) is not the sidebar's.
function SidebarViewBody({ panelKey }: ExtensionSidebarViewProps) {
  const context = useExtensionPanelContext()
  return (
    <div
      data-extension-sidebar-view-body={panelKey}
      className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
    >
      <ExtensionPanelShownProvider shown>
        <ExtensionPanelHost
          panelKey={panelKey}
          placement="workspace"
          context={context}
          className="min-h-0 min-w-0 flex-1"
        />
      </ExtensionPanelShownProvider>
    </div>
  )
}
