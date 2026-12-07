"use client"

/**
 * The minimal command palette (plan §8.2, `Mod+Shift+P`): lists extension
 * commands first (title in the current language, the extension name as a
 * keyword, the keybinding at the row's end), runs one with `invokeCommand`
 * and reports a `CallOutcome` error as a toast; Codeg's own commands join
 * later. The host owns the open state and the shortcuts and is mounted once
 * per window next to the other global listeners (plan deltas D53). Export
 * names and props are final.
 *
 * Keybindings (deltas D47): the host registers the extension commands'
 * keybindings as the shortcut registry's dynamic entries and listens for
 * them, by the rules of the workspace's own listener
 * (`WorkspaceChromeController`): on `document`, bubbling; not while a
 * shortcut is being recorded; a Ctrl chord in a terminal is the terminal's.
 * A keybinding that clashes with a built-in shortcut is left out (the
 * built-in one wins), said so on its row here and in the console.
 */

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"

import {
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandShortcut,
} from "@/components/ui/command"
import { useIsMac } from "@/hooks/use-is-mac"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { formatExtensionKey, parseExtensionKey } from "@/lib/extensions/ids"
import { resolveExtensionShortcuts } from "@/lib/extensions/keybindings"
import { useExtensionText } from "@/lib/extensions/text"
import type { InstanceId } from "@/lib/extensions/types.gen"
import {
  COMMAND_PALETTE_SHORTCUT,
  findBuiltInShortcutConflict,
  formatShortcutLabel,
  getDynamicShortcuts,
  isShortcutRecorderArmed,
  matchShortcutEvent,
  setDynamicShortcuts,
} from "@/lib/keyboard-shortcuts"
import { cn } from "@/lib/utils"
import { selectCommands, useExtensionsStore } from "@/stores/extensions-store"

import { runExtensionCommand } from "./run-command"
import { useExtensionName, useExtensionUiEnabled } from "./use-extension-ui"

export interface CommandPaletteProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** One command, ready to list. */
interface PaletteRow {
  /** `ext:<instance>:<command>`: the item's unique value. */
  key: string
  instance: InstanceId
  command: string
  /** The command title in the current language (extension text). */
  title: string
  /** The extension's name (extension text). */
  name: string
  /** The declared keybinding in the registry's syntax, if readable. */
  shortcut: string | null
  /** The keybinding lost to a built-in (or an earlier extension's). */
  clash: boolean
}

export function CommandPalette({ open, onOpenChange }: CommandPaletteProps) {
  const enabled = useExtensionUiEnabled()
  const t = useTranslations("extensions.U3")
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const isMac = useIsMac()
  const { shortcuts } = useShortcutSettings()
  const extensions = useExtensionsStore((state) => state.extensions)
  const inputRef = useRef<HTMLInputElement>(null)

  const rows = useMemo((): PaletteRow[] => {
    if (!enabled) return []
    const entries = selectCommands(extensions)
    const resolution = resolveExtensionShortcuts(entries, shortcuts)
    const bound = new Map<string, string>()
    for (const entry of resolution.shortcuts)
      bound.set(entry.key, entry.shortcut)
    const clashed = new Map<string, string>()
    for (const entry of resolution.clashes)
      clashed.set(entry.key, entry.shortcut)
    return entries.map(({ extension, command }) => {
      const key = formatExtensionKey(extension.instance, command.id)
      return {
        key,
        instance: extension.instance,
        command: command.id,
        title: text(command.title).trim() || command.id,
        name: nameOf(extension),
        shortcut: bound.get(key) ?? clashed.get(key) ?? null,
        clash: clashed.has(key),
      }
    })
  }, [enabled, extensions, shortcuts, text, nameOf])

  if (!enabled) return null

  const run = (row: PaletteRow) => {
    onOpenChange(false)
    void runExtensionCommand(
      { instance: row.instance, command: row.command },
      t("commandFailed", { name: row.name })
    )
  }

  return (
    <CommandDialog
      title={t("palette.title")}
      open={open}
      onOpenChange={onOpenChange}
      onOpenAutoFocus={(event) => {
        // Focus the input by hand: `autoFocus` would leave the dialog's
        // focus trap without a remembered element (see SearchCommandDialog).
        event.preventDefault()
        inputRef.current?.focus()
      }}
    >
      <CommandInput ref={inputRef} placeholder={t("palette.placeholder")} />
      <CommandList className="max-h-96">
        <CommandEmpty>{t("palette.empty")}</CommandEmpty>
        {rows.length > 0 ? (
          <CommandGroup heading={t("palette.extensionCommands")}>
            {rows.map((row) => (
              <CommandItem
                key={row.key}
                value={row.key}
                keywords={[row.title, row.name]}
                onSelect={() => run(row)}
                data-extension-command={row.key}
              >
                {/* Extension text, rendered as text only. */}
                <span className="min-w-0 truncate">{row.title}</span>
                <span className="min-w-0 shrink truncate text-xs text-muted-foreground">
                  {row.name}
                </span>
                {row.shortcut ? (
                  <>
                    {row.clash ? (
                      <span className="ms-auto shrink-0 text-xs text-tone-warning">
                        {t("palette.keybindingClash")}
                      </span>
                    ) : null}
                    <CommandShortcut
                      className={cn(
                        "shrink-0",
                        row.clash && "ms-2 line-through opacity-60"
                      )}
                    >
                      {formatShortcutLabel(row.shortcut, isMac)}
                    </CommandShortcut>
                  </>
                ) : null}
              </CommandItem>
            ))}
          </CommandGroup>
        ) : null}
      </CommandList>
    </CommandDialog>
  )
}

/** Owns the palette's open state and its shortcut, and the extension
 *  commands' keybindings; renders the palette. While the switch is off it
 *  follows the switch alone: the shortcut settings, the contributions and
 *  the key listener all live below it (and the open state goes with them). */
export function CommandPaletteHost() {
  const enabled = useExtensionUiEnabled()
  return enabled ? <EnabledCommandPaletteHost /> : null
}

function EnabledCommandPaletteHost() {
  const [open, setOpen] = useState(false)
  const t = useTranslations("extensions.U3")
  const nameOf = useExtensionName()
  const { shortcuts } = useShortcutSettings()
  const extensions = useExtensionsStore((state) => state.extensions)

  const resolution = useMemo(
    () => resolveExtensionShortcuts(selectCommands(extensions), shortcuts),
    [extensions, shortcuts]
  )

  // The registry's dynamic entries: what takes effect, built-ins excluded.
  useEffect(() => {
    setDynamicShortcuts(resolution.shortcuts)
    return () => setDynamicShortcuts([])
  }, [resolution])

  useEffect(() => {
    for (const clash of resolution.clashes) {
      console.warn(
        "[Extensions] keybinding left out, it clashes:",
        clash.key,
        clash.shortcut,
        clash.rival
      )
    }
    for (const key of resolution.invalid) {
      console.warn("[Extensions] keybinding not readable:", key)
    }
  }, [resolution])

  // The listener reads the latest values without re-subscribing.
  const latestRef = useRef({ shortcuts, extensions, t, nameOf })
  useEffect(() => {
    latestRef.current = { shortcuts, extensions, t, nameOf }
  })

  useEffect(() => {
    function handleKeyDown(event: KeyboardEvent) {
      if (event.defaultPrevented || isShortcutRecorderArmed()) return
      // A Ctrl chord belongs to a focused terminal (as in
      // WorkspaceChromeController); Cmd carries no shell meaning.
      if (
        event.ctrlKey &&
        !event.metaKey &&
        event.target instanceof Element &&
        event.target.closest('[data-terminal-panel-region="true"]')
      ) {
        return
      }
      const latest = latestRef.current
      if (
        matchShortcutEvent(event, COMMAND_PALETTE_SHORTCUT) &&
        !findBuiltInShortcutConflict(COMMAND_PALETTE_SHORTCUT, latest.shortcuts)
      ) {
        event.preventDefault()
        setOpen((prev) => !prev)
        return
      }
      for (const entry of getDynamicShortcuts()) {
        if (!matchShortcutEvent(event, entry.shortcut)) continue
        const parts = parseExtensionKey(entry.key)
        if (!parts) continue
        event.preventDefault()
        const extension = latest.extensions.get(parts.instance)
        const name = extension ? latest.nameOf(extension) : parts.instance
        void runExtensionCommand(
          { instance: parts.instance, command: parts.id },
          latest.t("commandFailed", { name })
        )
        return
      }
    }
    document.addEventListener("keydown", handleKeyDown)
    return () => document.removeEventListener("keydown", handleKeyDown)
  }, [])

  return <CommandPalette open={open} onOpenChange={setOpen} />
}
