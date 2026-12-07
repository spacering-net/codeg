"use client"

/**
 * An extension's settings form, generated from its settings schema (plan
 * §8.2 "扩展设置"). U4 replaces this file: string, number, integer,
 * boolean, enum, multiline, secret ("set" only, `extensions_settings_set_secret`),
 * min/max, "restore defaults", save with the read `target`, and the
 * "settings need repair" issues. U1 shows it in the settings dialog. The
 * export name and props are final.
 */

import type { InstanceId, SettingsView } from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"

export interface ExtensionSettingsFormProps {
  /** Whose settings (`dev:` for a development link). */
  instance: InstanceId
  /** A save or reset succeeded; `view` is what the backend holds now. */
  onSaved?: (view: SettingsView) => void
  /** The user left without saving. */
  onCancel?: () => void
  className?: string
}

export function ExtensionSettingsForm({
  instance,
  className,
}: ExtensionSettingsFormProps) {
  // NOT_IMPLEMENTED(U4): read `extensions_settings_get` and render the form.
  return (
    <div
      data-ext-stub="U4"
      data-instance={instance}
      className={cn("min-h-0", className)}
    />
  )
}
