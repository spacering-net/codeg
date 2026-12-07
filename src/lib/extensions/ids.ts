/**
 * Extension ids on the frontend: instance ids, panel keys and the other
 * `ext:<instance>:<id>` keys (aux tabs, sidebar rows, themes, quick messages,
 * automation templates). Build and read them only through these helpers.
 *
 * Mirrors `codeg_extension::ids` (`PanelKey`'s `Display` and `FromStr`): the
 * extension id has no `:`, so the first `:` after the optional `dev:` prefix
 * ends the instance.
 */

import type { ExtensionId, InstanceId, PanelKey } from "./types.gen"

/** Every extension key starts with it (`codeg_extension::ids::PANEL_KEY_PREFIX`). */
export const EXTENSION_KEY_PREFIX = "ext:"
/** A development link's instance id prefix (`DEV_INSTANCE_PREFIX`). */
export const DEV_INSTANCE_PREFIX = "dev:"
/** `MAX_EXTENSION_ID_LEN`. */
export const MAX_EXTENSION_ID_LEN = 64

const EXTENSION_ID_RE =
  /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/

/** Whether `value` is a well-formed manifest id (`<publisher>.<name>`). */
export function isExtensionId(value: string): value is ExtensionId {
  return value.length <= MAX_EXTENSION_ID_LEN && EXTENSION_ID_RE.test(value)
}

/** Whether `value` is an instance id: an extension id, `dev:` prefixed or not. */
export function isInstanceId(value: string): value is InstanceId {
  return isExtensionId(
    value.startsWith(DEV_INSTANCE_PREFIX)
      ? value.slice(DEV_INSTANCE_PREFIX.length)
      : value
  )
}

/** Whether the instance is a linked development folder. */
export function isDevInstance(instance: InstanceId): boolean {
  return instance.startsWith(DEV_INSTANCE_PREFIX)
}

/** The manifest id behind an instance (`dev:acme.board` → `acme.board`). */
export function extensionIdOf(instance: InstanceId): ExtensionId {
  return isDevInstance(instance)
    ? instance.slice(DEV_INSTANCE_PREFIX.length)
    : instance
}

/** The development link's instance of a manifest id. */
export function devInstanceOf(id: ExtensionId): InstanceId {
  return `${DEV_INSTANCE_PREFIX}${id}`
}

/** One `ext:<instance>:<id>` key, read. */
export interface ExtensionKeyParts {
  instance: InstanceId
  /** The panel, theme, quick message … id within the extension. */
  id: string
}

/** `ext:<instance>:<id>`. */
export function formatExtensionKey(instance: InstanceId, id: string): string {
  return `${EXTENSION_KEY_PREFIX}${instance}:${id}`
}

/** The parts of an `ext:<instance>:<id>` key, or `null` when it is not one. */
export function parseExtensionKey(key: string): ExtensionKeyParts | null {
  if (!key.startsWith(EXTENSION_KEY_PREFIX)) return null
  let rest = key.slice(EXTENSION_KEY_PREFIX.length)
  let dev = false
  if (rest.startsWith(DEV_INSTANCE_PREFIX)) {
    dev = true
    rest = rest.slice(DEV_INSTANCE_PREFIX.length)
  }
  const colon = rest.indexOf(":")
  if (colon < 0) return null
  const bare = rest.slice(0, colon)
  const id = rest.slice(colon + 1)
  if (!isExtensionId(bare) || id.length === 0) return null
  return { instance: dev ? devInstanceOf(bare) : bare, id }
}

/** Whether `key` is an extension's key (a stored preference may hold one
 *  whose extension is not installed right now). */
export function isExtensionKey(key: string): boolean {
  return parseExtensionKey(key) !== null
}

/** A panel's frontend id. */
export function formatPanelKey(instance: InstanceId, panel: string): PanelKey {
  return formatExtensionKey(instance, panel)
}

/** One panel key, read. */
export interface PanelKeyParts {
  instance: InstanceId
  panel: string
}

/** The instance and panel of a panel key, or `null` when it is not one. */
export function parsePanelKey(key: string): PanelKeyParts | null {
  const parts = parseExtensionKey(key)
  return parts ? { instance: parts.instance, panel: parts.id } : null
}

/** Whether `value` is a panel key. */
export function isPanelKey(value: unknown): value is PanelKey {
  return typeof value === "string" && parseExtensionKey(value) !== null
}

/** The instance a panel key belongs to, or `null` when it is not one. */
export function panelKeyInstance(key: string): InstanceId | null {
  return parseExtensionKey(key)?.instance ?? null
}
