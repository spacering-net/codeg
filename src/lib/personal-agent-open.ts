/**
 * Opening the assistants page's settings — or a tab of the page's
 * assistant's own page — from another window (10.5): the settings window's
 * "moved to the assistants page — [Open]", and the composer's "Manage
 * executor configs…" in a window that is not a workspace.
 *
 * The workspace's `PersonalAgentOpenBridge` takes it, in the window that is
 * open or, on the web with none open, in a new one (`/workspace?pa=<page>`).
 */

import type { BotTab, SettingsPage } from "@/stores/personal-agent-ui-store"
import { workspaceRequest } from "@/lib/workspace-request"

/** What another window may ask for: a page of the settings, a tab of the
 *  page's assistant's own page, or the assistants themselves (the
 *  sidebar's group of them, and the primary's conversation). */
export type PersonalAgentPage = SettingsPage | BotTab | "assistants"

const SETTINGS_PAGES: readonly SettingsPage[] = [
  "communication",
  "projects",
  "proactive",
  "automation",
  "about",
]

const BOT_TABS: readonly BotTab[] = [
  "identity",
  "persona",
  "notify",
  "advanced",
]

export function isSettingsPage(v: unknown): v is SettingsPage {
  return (
    typeof v === "string" && (SETTINGS_PAGES as readonly string[]).includes(v)
  )
}

export function isBotTab(v: unknown): v is BotTab {
  return typeof v === "string" && (BOT_TABS as readonly string[]).includes(v)
}

export function isPersonalAgentPage(v: unknown): v is PersonalAgentPage {
  return v === "assistants" || isSettingsPage(v) || isBotTab(v)
}

/** The pages the team had before every assistant was one on the sidebar
 *  (`?pa=workers` in an old link): the settings' first page now. */
const RETIRED_PAGES: readonly string[] = ["workers", "executors"]

/** The page `v` asks for — a retired one as the settings' first page —
 *  or `null` for none. */
export function personalAgentPageOf(v: unknown): PersonalAgentPage | null {
  if (isPersonalAgentPage(v)) return v
  return typeof v === "string" && RETIRED_PAGES.includes(v)
    ? "communication"
    : null
}

const request = workspaceRequest<PersonalAgentPage>({
  channel: "codeg:personal-agent-open",
  command: "open_personal_agent_page",
  event: "workspace://open-personal-agent",
  field: "page",
  param: "pa",
  accept: personalAgentPageOf,
})

/** Open the assistants page's settings (or its assistant's own page) at
 *  the page given, in the workspace. */
export const openPersonalAgentPage = request.send

export const takePersonalAgentPageFromAddress = request.takeFromAddress

/** In a workspace: take the requests other windows make. */
export const listenPersonalAgentOpen = request.listen
