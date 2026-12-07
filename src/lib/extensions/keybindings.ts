/**
 * Extension keybindings in the shortcut registry (plan §8.2 "命令面板",
 * deltas D47): a manifest keybinding (`Mod+Shift+L`) as the registry's
 * shortcut string (`mod+shift+l`), and the dynamic entries U3 adds to
 * `src/lib/keyboard-shortcuts.ts` (not stored in the user's shortcut
 * settings; a clash with a built-in shortcut keeps the built-in one and is
 * reported). U3 implements this file. Export names and shapes are final.
 */

import { notImplemented } from "./not-implemented"
import type { InstanceId, Keybinding } from "./types.gen"

/** One extension command's shortcut. */
export interface ExtensionShortcut {
  /** `ext:<instance>:<command>`. */
  key: string
  instance: InstanceId
  command: string
  /** In the registry's syntax (`parseShortcut` reads it). */
  shortcut: string
}

/** `Mod+Shift+L` → `mod+shift+l`, or `null` when it cannot be read. */
export function extensionKeybindingToShortcut(
  binding: Keybinding
): string | null {
  void binding
  // NOT_IMPLEMENTED(U3)
  throw notImplemented("U3")
}
