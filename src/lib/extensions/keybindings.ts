/**
 * Extension keybindings in the shortcut registry (plan §8.2 "命令面板",
 * deltas D47): a manifest keybinding (`Mod+Shift+L`) as the registry's
 * shortcut string (`mod+shift+l`), and the dynamic entries the command
 * palette host registers in `src/lib/keyboard-shortcuts.ts` (not stored in
 * the user's shortcut settings). A clash with a built-in shortcut (the
 * user's current binding, or the palette's own `Mod+Shift+P`) keeps the
 * built-in one and is reported; so is a clash with an earlier extension's
 * (the selectors' order decides which is earlier). Export names and shapes
 * are final.
 */

import {
  COMMAND_PALETTE_SHORTCUT,
  findBuiltInShortcutConflict,
  normalizeShortcut,
  parseShortcut,
  shortcutsConflict,
  type ShortcutSettings,
} from "@/lib/keyboard-shortcuts"

import { formatExtensionKey } from "./ids"
import type { CommandContribution, InstanceId, Keybinding } from "./types.gen"

/** One extension command's shortcut. */
export interface ExtensionShortcut {
  /** `ext:<instance>:<command>`. */
  key: string
  instance: InstanceId
  command: string
  /** In the registry's syntax (`parseShortcut` reads it). */
  shortcut: string
}

/** F1–F24: the only keys bound without a modifier. */
const FUNCTION_KEY = /^f([1-9]|1[0-9]|2[0-4])$/

/**
 * `Mod+Shift+L` → `mod+shift+l`, or `null` when it cannot be read: an
 * unknown modifier or key, or a key without `Mod` or `Alt` (it would fire
 * while typing), function keys excepted.
 */
export function extensionKeybindingToShortcut(
  binding: Keybinding
): string | null {
  const parsed = parseShortcut(binding)
  if (!parsed) return null
  if (!parsed.mod && !parsed.alt && !FUNCTION_KEY.test(parsed.key)) {
    return null
  }
  return normalizeShortcut(binding)
}

/** The id the palette's own shortcut is reported under. */
export const COMMAND_PALETTE_SHORTCUT_ID = "command_palette"

/** What an extension shortcut lost to. */
export type ExtensionShortcutRival =
  /** A built-in action's current binding (`ShortcutActionId`), or the
   *  palette's own shortcut ({@link COMMAND_PALETTE_SHORTCUT_ID}). */
  | { kind: "builtin"; id: string }
  /** An earlier extension command's shortcut. */
  | { kind: "extension"; key: string }

/** An extension shortcut left out because it clashes. */
export interface ExtensionShortcutClash extends ExtensionShortcut {
  rival: ExtensionShortcutRival
}

/** The registry's view of every extension command's keybinding. */
export interface ExtensionShortcutResolution {
  /** The shortcuts that take effect, in the commands' order. */
  shortcuts: ExtensionShortcut[]
  /** The ones left out, each with what it clashed with. */
  clashes: ExtensionShortcutClash[]
  /** Command keys whose keybinding could not be read. */
  invalid: string[]
}

/** What {@link resolveExtensionShortcuts} reads of a command entry (the
 *  extensions store's `ExtensionCommandEntry` fits). */
export interface ExtensionCommandSource {
  extension: { instance: InstanceId }
  command: CommandContribution
}

/**
 * Sort the commands' keybindings into those that take effect and those that
 * do not: unreadable, clashing with a built-in binding in `builtIns` (the
 * user's current settings), or clashing with an earlier command's.
 */
export function resolveExtensionShortcuts(
  commands: readonly ExtensionCommandSource[],
  builtIns: ShortcutSettings
): ExtensionShortcutResolution {
  const shortcuts: ExtensionShortcut[] = []
  const clashes: ExtensionShortcutClash[] = []
  const invalid: string[] = []
  for (const { extension, command } of commands) {
    if (!command.keybinding) continue
    const key = formatExtensionKey(extension.instance, command.id)
    const shortcut = extensionKeybindingToShortcut(command.keybinding)
    if (!shortcut) {
      invalid.push(key)
      continue
    }
    const entry: ExtensionShortcut = {
      key,
      instance: extension.instance,
      command: command.id,
      shortcut,
    }
    const rival = rivalOf(shortcut, builtIns, shortcuts)
    if (rival) clashes.push({ ...entry, rival })
    else shortcuts.push(entry)
  }
  return { shortcuts, clashes, invalid }
}

function rivalOf(
  shortcut: string,
  builtIns: ShortcutSettings,
  taken: readonly ExtensionShortcut[]
): ExtensionShortcutRival | null {
  if (shortcutsConflict(COMMAND_PALETTE_SHORTCUT, shortcut)) {
    return { kind: "builtin", id: COMMAND_PALETTE_SHORTCUT_ID }
  }
  const builtIn = findBuiltInShortcutConflict(shortcut, builtIns)
  if (builtIn) return { kind: "builtin", id: builtIn }
  const earlier = taken.find((entry) =>
    shortcutsConflict(entry.shortcut, shortcut)
  )
  return earlier ? { kind: "extension", key: earlier.key } : null
}
