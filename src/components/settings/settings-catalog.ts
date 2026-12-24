import type { ComponentType } from "react"
import {
  Bot,
  Bubbles,
  Compass,
  FileSpreadsheet,
  GitBranch,
  Globe,
  Keyboard,
  MessageSquareText,
  Mic,
  MonitorCog,
  Palette,
  SendHorizontal,
  Server,
  Settings,
  SlidersHorizontal,
} from "lucide-react"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { hasRemoteAccessUi } from "@/lib/remote-access/use-remote-access"

/**
 * The one list of Settings pages, which both UIs are derived from: the
 * desktop Settings window's nav (`settings-shell.tsx`) and the phone UI's
 * Settings tab (`components/mobile/settings/`). Do not write another list.
 *
 * Every entry must say where the phone shows it — a group of the Settings
 * tab, or `false` for a page the phone leaves out — so a new page cannot be
 * forgotten there: the phone's renderer table is typed against
 * {@link PhoneSettingsSectionId} and fails to compile without it, and
 * `settings-catalog.test.ts` checks the rest (AGENTS.md, "two UIs").
 */

/** The phone Settings tab's groups that hold Settings pages, in tab order. */
export const PHONE_SETTINGS_GROUPS = [
  "agentsModels",
  "preferences",
  "system",
] as const
export type PhoneSettingsGroup = (typeof PHONE_SETTINGS_GROUPS)[number]

export type SettingsNavLabelKey =
  | "general"
  | "appearance"
  | "agents"
  | "model_providers"
  | "collaboration"
  | "browser"
  | "computer_use"
  | "quick_messages"
  | "shortcuts"
  | "version_control"
  | "voice"
  | "chat_channels"
  | "system"
  | "remote_access"
  | "logs"

export interface SettingsCatalogEntry {
  /** The page's slug: `href` is `/settings/<id>`, and the phone's `s=`. */
  id: string
  href: string
  /** Under `SettingsShell.nav`. */
  labelKey: SettingsNavLabelKey
  icon: ComponentType<{ className?: string }>
  /** Whether this window lists the page at all; both UIs ask the same. */
  visible?: () => boolean
  /** The phone Settings tab's group and the row's place in it, or
   *  `false`: not on the phone. */
  phone: { group: PhoneSettingsGroup; order: number } | false
}

/**
 * Remote access is listed where it can be managed — the desktop's own windows
 * and a browser on direct access — and inside a relay's Shell, where the page
 * says to manage it on the computer instead. A remote workspace window does
 * not list it: the remote access it would show is not this computer's.
 *
 * The Browser page is deliberately not runtime-bound. Most of what it holds
 * is a desktop browser engine, but site rules, what a server starting in a
 * terminal does and the terminal's link menu all still decide something in a
 * browser session, and that page is the only place they can be set.
 */
export function showsRemoteAccessNav(): boolean {
  if (typeof window === "undefined") return false
  return hasRemoteAccessUi() || isReachedThroughRelay()
}

/** In the desktop nav's order. */
export const SETTINGS_CATALOG = [
  {
    id: "appearance",
    href: "/settings/appearance",
    labelKey: "appearance",
    icon: Palette,
    phone: { group: "preferences", order: 1 },
  },
  {
    id: "general",
    href: "/settings/general",
    labelKey: "general",
    icon: SlidersHorizontal,
    phone: { group: "preferences", order: 2 },
  },
  {
    id: "collaboration",
    href: "/settings/collaboration",
    labelKey: "collaboration",
    icon: Bubbles,
    phone: { group: "agentsModels", order: 3 },
  },
  {
    id: "agents",
    href: "/settings/agents",
    labelKey: "agents",
    icon: Bot,
    phone: { group: "agentsModels", order: 1 },
  },
  {
    id: "model-providers",
    href: "/settings/model-providers",
    labelKey: "model_providers",
    icon: Server,
    phone: { group: "agentsModels", order: 2 },
  },
  {
    id: "quick-messages",
    href: "/settings/quick-messages",
    labelKey: "quick_messages",
    icon: MessageSquareText,
    phone: { group: "agentsModels", order: 4 },
  },
  {
    id: "browser",
    href: "/settings/browser",
    labelKey: "browser",
    icon: Compass,
    phone: { group: "preferences", order: 4 },
  },
  {
    id: "computer-use",
    href: "/settings/computer-use",
    labelKey: "computer_use",
    icon: MonitorCog,
    phone: { group: "preferences", order: 5 },
  },
  {
    id: "voice",
    href: "/settings/voice",
    labelKey: "voice",
    icon: Mic,
    phone: { group: "preferences", order: 6 },
  },
  {
    // Keyboard shortcuts mean nothing without a keyboard.
    id: "shortcuts",
    href: "/settings/shortcuts",
    labelKey: "shortcuts",
    icon: Keyboard,
    phone: false,
  },
  {
    id: "version-control",
    href: "/settings/version-control",
    labelKey: "version_control",
    icon: GitBranch,
    phone: { group: "preferences", order: 3 },
  },
  {
    id: "chat-channels",
    href: "/settings/chat-channels",
    labelKey: "chat_channels",
    icon: SendHorizontal,
    phone: { group: "agentsModels", order: 5 },
  },
  {
    id: "remote-access",
    href: "/settings/remote-access",
    labelKey: "remote_access",
    icon: Globe,
    visible: showsRemoteAccessNav,
    phone: { group: "system", order: 1 },
  },
  {
    id: "logs",
    href: "/settings/logs",
    labelKey: "logs",
    icon: FileSpreadsheet,
    phone: { group: "system", order: 3 },
  },
  {
    id: "system",
    href: "/settings/system",
    labelKey: "system",
    icon: Settings,
    phone: { group: "system", order: 2 },
  },
] as const satisfies readonly SettingsCatalogEntry[]

type CatalogEntry = (typeof SETTINGS_CATALOG)[number]
export type SettingsSectionId = CatalogEntry["id"]
export type PhoneSettingsSectionId = Extract<
  CatalogEntry,
  { phone: { group: PhoneSettingsGroup } }
>["id"]

function isVisible(entry: SettingsCatalogEntry): boolean {
  return entry.visible ? entry.visible() : true
}

export function catalogEntry(id: SettingsSectionId): SettingsCatalogEntry {
  return SETTINGS_CATALOG.find((entry) => entry.id === id)!
}

/** The desktop nav for one window: every page it shows, in nav order. */
export function desktopSettingsNav(): SettingsCatalogEntry[] {
  return SETTINGS_CATALOG.filter(isVisible)
}

/** An entry the phone shows, by its phone id. */
export type PhoneSettingsEntry = SettingsCatalogEntry & {
  id: PhoneSettingsSectionId
  phone: Exclude<SettingsCatalogEntry["phone"], false>
}

/** Every entry the phone shows, in catalog order. */
const PHONE_ENTRIES = SETTINGS_CATALOG.filter(
  (entry) => entry.phone !== false
) as readonly PhoneSettingsEntry[]

/** The phone Settings tab's rows of one group, as this window shows them —
 *  group, place and visibility all as the catalog says. */
export function phoneSettingsGroup(
  group: PhoneSettingsGroup
): PhoneSettingsEntry[] {
  return PHONE_ENTRIES.filter(
    (entry) => entry.phone.group === group && isVisible(entry)
  ).sort((a, b) => a.phone.order - b.phone.order)
}

/** Every phone section, in no particular order. */
export const PHONE_SETTINGS_SECTION_IDS: readonly PhoneSettingsSectionId[] =
  PHONE_ENTRIES.map((entry) => entry.id)

/** `value` as a phone section this window shows, or `null` (an unknown
 *  section, one the phone leaves out, or one hidden here). */
export function phoneSettingsSectionOf(
  value: string | null
): PhoneSettingsSectionId | null {
  if (value == null) return null
  const id = PHONE_SETTINGS_SECTION_IDS.find((s) => s === value)
  if (id == null) return null
  return isVisible(catalogEntry(id)) ? id : null
}
