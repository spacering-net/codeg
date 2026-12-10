"use client"

/**
 * Small pieces every extension mount point shares (plan §8.2).
 *
 * - {@link useExtensionUiEnabled}: whether the mount points show anything.
 *   It reads the extensions store's mirror of the "Experimental: Extensions"
 *   switch (`enabled`, kept by `ExtensionsSync`) rather than the switch
 *   itself, so a mount point never starts a backend read of its own: the
 *   sync reads the switch once per window, and the store holds no
 *   contributions while it is off.
 * - {@link useExtensionName}: an extension's name as the mount points show
 *   it, in the current language; a development link says so.
 */

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { extensionIdOf, isDevInstance } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
} from "@/lib/extensions/types.gen"
import { useExtensionsStore } from "@/stores/extensions-store"

/** Whether extension mount points render (and subscribe) at all. */
export function useExtensionUiEnabled(): boolean {
  return useExtensionsStore((state) => state.enabled)
}

/**
 * The contributions while the switch is on, else `null`: the one store read
 * a mount point that lists contributions makes. While the switch is off it
 * changes only with the switch, so nothing else re-renders the mount point;
 * while it is on, only with the declarations (not with what extensions push:
 * read that through the store's live parts, `statusBarOf` and the like).
 */
export function useEnabledExtensions(): ReadonlyMap<
  InstanceId,
  ExtensionContributions
> | null {
  return useExtensionsStore((state) =>
    state.enabled ? state.extensions : null
  )
}

/** What {@link useExtensionName} reads of an extension. */
export type ExtensionNameSource = Pick<
  ExtensionContributions,
  "instance" | "title"
>

/**
 * The extension's name to show beside one of its titles (a sidebar row, a
 * page, a menu item), or `null` when the title already says it: equal to the
 * name or containing it as a word ("Jira Workbench" by "Jira"), ignoring case.
 */
export function nameHint(name: string, title: string): string | null {
  const needle = name.trim().toLocaleLowerCase()
  if (needle === "") return null
  const haystack = title.toLocaleLowerCase()
  // As a word: not inside a Latin word or number ("Git" is not in "Digital").
  const word = /[a-z0-9]/
  for (
    let at = haystack.indexOf(needle);
    at !== -1;
    at = haystack.indexOf(needle, at + 1)
  ) {
    const before = haystack[at - 1] ?? ""
    const after = haystack[at + needle.length] ?? ""
    if (!word.test(before) && !word.test(after)) return null
  }
  return name
}

/**
 * The resolver of an extension's display name: its title in the current
 * language (its id when it has none), marked as a development link for a
 * `dev:` instance. Extension text: render it as text only.
 */
export function useExtensionName(): (extension: ExtensionNameSource) => string {
  const text = useExtensionText()
  const t = useTranslations("extensions.U3")
  return useCallback(
    (extension: ExtensionNameSource) => {
      const name =
        text(extension.title).trim() || extensionIdOf(extension.instance)
      return isDevInstance(extension.instance) ? t("devName", { name }) : name
    },
    [text, t]
  )
}
