import { afterEach, describe, expect, it } from "vitest"

import {
  DEFAULT_SHORTCUTS,
  findBuiltInShortcutConflict,
  getDynamicShortcuts,
  setDynamicShortcuts,
  subscribeDynamicShortcuts,
} from "@/lib/keyboard-shortcuts"

import {
  extensionKeybindingToShortcut,
  resolveExtensionShortcuts,
  type ExtensionCommandSource,
} from "./keybindings"

function command(
  instance: string,
  id: string,
  keybinding?: string
): ExtensionCommandSource {
  return {
    extension: { instance },
    command: { id, title: { en: id }, keybinding: keybinding ?? null },
  }
}

afterEach(() => {
  setDynamicShortcuts([])
})

describe("extensionKeybindingToShortcut", () => {
  it("turns Mod+Shift+L into mod+shift+l", () => {
    expect(extensionKeybindingToShortcut("Mod+Shift+L")).toBe("mod+shift+l")
    // The other spellings of the platform modifier read as `mod`, and the
    // modifiers come out in the registry's fixed order.
    expect(extensionKeybindingToShortcut("Shift+Cmd+L")).toBe("mod+shift+l")
    expect(extensionKeybindingToShortcut("Ctrl+Alt+K")).toBe("mod+alt+k")
    expect(extensionKeybindingToShortcut("Alt+ArrowUp")).toBe("alt+arrowup")
    // A function key needs no modifier.
    expect(extensionKeybindingToShortcut("F5")).toBe("f5")
  })

  it("rejects a keybinding it cannot read", () => {
    for (const binding of [
      "",
      "Mod+Hyper+L",
      "Mod+Shift",
      "Mod+NotAKey",
      // Without Mod or Alt it would fire while typing.
      "L",
      "Shift+L",
    ]) {
      expect(extensionKeybindingToShortcut(binding)).toBeNull()
    }
  })

  it("keeps the built-in shortcut on a clash and reports it", () => {
    const commands = [
      command("acme.jira", "search", "Mod+K"),
      command("acme.jira", "sync", "Mod+Shift+J"),
      command("acme.jira", "palette", "Mod+Shift+P"),
      command("acme.jira", "plain"),
      command("acme.jira", "broken", "Mod+Hyper+J"),
      command("acme.linear", "sync", "Cmd+Shift+J"),
    ]
    const resolution = resolveExtensionShortcuts(commands, DEFAULT_SHORTCUTS)

    expect(resolution.shortcuts).toEqual([
      {
        key: "ext:acme.jira:sync",
        instance: "acme.jira",
        command: "sync",
        shortcut: "mod+shift+j",
      },
    ])
    expect(resolution.clashes).toEqual([
      expect.objectContaining({
        key: "ext:acme.jira:search",
        shortcut: "mod+k",
        rival: { kind: "builtin", id: "toggle_search" },
      }),
      expect.objectContaining({
        key: "ext:acme.jira:palette",
        rival: { kind: "builtin", id: "command_palette" },
      }),
      expect.objectContaining({
        key: "ext:acme.linear:sync",
        rival: { kind: "extension", key: "ext:acme.jira:sync" },
      }),
    ])
    expect(resolution.invalid).toEqual(["ext:acme.jira:broken"])

    // The user's current binding is what counts, not the default: rebinding
    // search frees Mod+K and takes Mod+Shift+J from both sync commands.
    const rebound = { ...DEFAULT_SHORTCUTS, toggle_search: "mod+shift+j" }
    const after = resolveExtensionShortcuts(commands, rebound)
    expect(after.shortcuts.map((entry) => entry.key)).toEqual([
      "ext:acme.jira:search",
    ])
    expect(
      after.clashes
        .filter(
          (clash) =>
            clash.rival.kind === "builtin" && clash.rival.id === "toggle_search"
        )
        .map((clash) => clash.key)
    ).toEqual(["ext:acme.jira:sync", "ext:acme.linear:sync"])
    expect(findBuiltInShortcutConflict("mod+shift+j", rebound)).toBe(
      "toggle_search"
    )
    // An unbound action takes nothing.
    expect(
      findBuiltInShortcutConflict("mod+k", {
        ...DEFAULT_SHORTCUTS,
        toggle_search: "",
      })
    ).toBeNull()
  })

  it("registers the dynamic entries outside the stored settings", () => {
    const heard: number[] = []
    const off = subscribeDynamicShortcuts(() => heard.push(heard.length))
    const entries = [{ key: "ext:acme.jira:sync", shortcut: "mod+shift+j" }]
    setDynamicShortcuts(entries)
    expect(getDynamicShortcuts()).toBe(entries)
    setDynamicShortcuts(entries)
    expect(heard).toHaveLength(1)
    setDynamicShortcuts([])
    expect(getDynamicShortcuts()).toEqual([])
    expect(heard).toHaveLength(2)
    off()
    expect(localStorage.getItem("settings:shortcuts:v1")).toBeNull()
  })
})
