"use client"

import { lazy, type ComponentType } from "react"

import type { PhoneSettingsSectionId } from "@/components/settings/settings-catalog"

/**
 * What a Settings page gets on the phone. `sub` is its own drill-down level
 * from the address (`&sub=`: an agent's details, a quick message's editor),
 * unchecked — the page validates it and falls back to its list. Drilling in
 * is a new history entry over the same screen (`openSub`), so the phone's
 * back, the iOS edge swipe and the browser's back all lead out of it, and
 * the page is never mounted again on the way.
 */
export interface PhoneSettingsSectionProps {
  sub: string | null
  /** A new history entry with `sub` (`null`: the page's top level). */
  openSub: (sub: string | null) => void
  /** This entry's `sub` swapped, no new entry (a deleted item, say). */
  replaceSub: (sub: string | null) => void
  /** One step back through history (out of `sub`, or off the page). */
  back: () => void
}

export interface PhoneSettingsRenderer {
  component: ComponentType<PhoneSettingsSectionProps>
  /** The page draws its own header (`MobileSettingsBar`, in
   *  `./mobile-settings-bar`) and the bounded host under it — a header
   *  whose title and back change with its drill-down. Otherwise the screen
   *  (`mobile-settings-section-screen`) draws both, with the page's name. */
  ownsChrome?: boolean
}

/**
 * Every phone Settings page and what draws it — the desktop's own page
 * component, unforked (AGENTS.md, "two UIs"); only a list-and-details page
 * gets an adapter under `components/mobile/settings/<page>/` that lays out
 * the parts the page hands it. Typed against the catalog: a page added
 * there without a renderer here does not compile.
 */
export const PHONE_SECTION_RENDERERS = {
  agents: {
    component: lazy(() => import("./agents/mobile-settings-agents")),
    ownsChrome: true,
  },
  "model-providers": {
    component: lazy(() =>
      import("@/components/settings/model-provider-settings").then((m) => ({
        default: () => <m.ModelProviderSettings />,
      }))
    ),
  },
  collaboration: {
    component: lazy(() =>
      import("@/components/settings/collaboration-settings").then((m) => ({
        default: () => <m.CollaborationSettings />,
      }))
    ),
  },
  "quick-messages": {
    component: lazy(
      () => import("./quick-messages/mobile-settings-quick-messages")
    ),
    ownsChrome: true,
  },
  "chat-channels": {
    component: lazy(() =>
      import("@/components/settings/chat-channel-settings").then((m) => ({
        default: () => <m.ChatChannelSettings />,
      }))
    ),
  },
  appearance: {
    component: lazy(() =>
      import("@/components/settings/appearance-settings").then((m) => ({
        default: () => <m.AppearanceSettings />,
      }))
    ),
  },
  general: {
    component: lazy(() =>
      import("@/components/settings/general-settings").then((m) => ({
        default: () => <m.GeneralSettings />,
      }))
    ),
  },
  "version-control": {
    component: lazy(() =>
      import("@/components/settings/version-control-settings").then((m) => ({
        default: () => <m.VersionControlSettings />,
      }))
    ),
  },
  browser: {
    component: lazy(() =>
      import("@/components/settings/browser-settings").then((m) => ({
        default: () => <m.BrowserSettings />,
      }))
    ),
  },
  "computer-use": {
    component: lazy(() =>
      import("@/components/settings/computer-use-settings").then((m) => ({
        default: () => <m.ComputerUseSettings />,
      }))
    ),
  },
  voice: {
    component: lazy(() =>
      import("@/components/settings/voice/voice-settings").then((m) => ({
        default: () => <m.VoiceSettingsPage />,
      }))
    ),
  },
  "remote-access": {
    component: lazy(() =>
      import("@/components/settings/remote-access/remote-access-settings").then(
        (m) => ({ default: () => <m.RemoteAccessSettings /> })
      )
    ),
  },
  system: {
    component: lazy(() =>
      import("@/components/settings/system-network-settings").then((m) => ({
        default: () => <m.SystemNetworkSettings />,
      }))
    ),
  },
  logs: {
    component: lazy(() =>
      import("@/components/settings/logs-settings").then((m) => ({
        default: () => <m.LogsSettings />,
      }))
    ),
  },
} satisfies Record<PhoneSettingsSectionId, PhoneSettingsRenderer>
