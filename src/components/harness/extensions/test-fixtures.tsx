/**
 * Shared by the Harness › Extensions tests: wire values, and the providers
 * the components run under. Tests only.
 */

import type { ReactNode } from "react"
import { NextIntlClientProvider } from "next-intl"

import { HarnessViewProvider } from "@/contexts/harness-view-context"
import fragment from "@/i18n/extensions/U1.json"
import enMessages from "@/i18n/messages/en.json"
import type {
  ExtensionDetail,
  ExtensionListItem,
  ExtensionPreview,
  ExtensionSourcesView,
  IndexStatus,
  InstallPreviewResponse,
} from "@/lib/extensions/types.gen"

/** This stream's English messages (the checkpoint merges them into
 *  `en.json` as `extensions.U1`; built here so the tests do not wait). */
export const m = fragment.en

const base = enMessages as unknown as Record<string, unknown>
const extensions = (base.extensions ?? {}) as Record<string, unknown>

export const messages = {
  ...base,
  extensions: { ...extensions, U1: fragment.en },
}

/** `en.json`-style text with its `{placeholders}` filled in. */
export function fill(text: string, values: Record<string, string>): string {
  return text.replace(/\{(\w+)\}/g, (whole, name: string) =>
    name in values ? values[name] : whole
  )
}

export function Providers({
  children,
  discoverEnabled,
}: {
  children: ReactNode
  /** `false`: the catalog switched off (`CODEG_HARNESS=off`). */
  discoverEnabled?: boolean
}) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={messages as never}
      onError={() => {}}
    >
      <HarnessViewProvider discoverEnabled={discoverEnabled}>
        {children}
      </HarnessViewProvider>
    </NextIntlClientProvider>
  )
}

export const CONSENT = `7b1e${"0".repeat(56)}92aa`
export const TREE = `9f2c${"1".repeat(56)}e41a`

export function listItem(
  overrides: Partial<ExtensionListItem> = {}
): ExtensionListItem {
  return {
    instance: "acme.board",
    version: "1.0.0",
    title: { en: "Board" },
    channel: "selfInstalled",
    source: {
      kind: "npm",
      spec: "npm:@acme/board",
      resolved: "@acme/board@1.0.0",
      official: false,
    },
    status: { kind: "active" },
    runtime: { kind: "running", pid: 4242 },
    runtimeMode: "resident",
    enabled: true,
    runsCode: true,
    highImpact: ["runsCode"],
    ...overrides,
  }
}

export function detailOf(
  item: ExtensionListItem,
  overrides: Partial<ExtensionDetail> = {}
): ExtensionDetail {
  return {
    item,
    manifest: {
      format: 1,
      id: item.instance.replace(/^dev:/, ""),
      version: item.version,
      codeg: ">=0.53.0",
      api: 1,
      title: item.title,
      capabilities: ["conversations:read"],
      contributes: {
        panels: [
          {
            id: "board",
            title: { en: "Kanban" },
            placements: ["page"],
            ui: "frame",
            nav: { badge: true },
          },
        ],
        commands: [
          { id: "sync", title: { en: "Sync" }, keybinding: "Mod+Shift+L" },
        ],
        tools: [
          {
            id: "search-issues",
            description: { en: "Search issues." },
            input: {},
          },
        ],
        settings: {
          version: 1,
          fields: [
            { key: "site", type: "string", title: { en: "Site" } },
            {
              key: "token",
              type: "string",
              title: { en: "Token" },
              secret: true,
            },
          ],
        },
      },
    },
    grants: {
      format: 1,
      capabilities: ["conversations:read"],
      hooks: ["prompt.before"],
      events: ["turn.completed"],
      execution: ["runtime"],
    },
    contentSha256: TREE,
    consentSha256: CONSENT,
    sourceSpec: { kind: "npm", package: "@acme/board" },
    integrity: { kind: "intact" },
    dataBytes: 12 * 1024,
    installedAtMs: Date.UTC(2026, 11, 1),
    ...overrides,
  }
}

export function previewOf(
  overrides: Partial<ExtensionPreview> = {}
): ExtensionPreview {
  return {
    id: "acme.board",
    version: "1.2.0",
    title: { en: "Board" },
    source: {
      kind: "npm",
      spec: "npm:@acme/board",
      resolved: "@acme/board@1.2.0",
      official: false,
    },
    runsCode: true,
    grants: {
      format: 1,
      capabilities: ["conversations:read", "notify"],
      hooks: ["permission.request"],
    },
    highImpact: [
      "runsCode",
      "answersPermissions",
      "rewritesPrompts",
      "addsAgentTools",
    ],
    contentSha256: TREE,
    consentSha256: CONSENT,
    notes: [],
    ...overrides,
  }
}

export function staged(
  overrides: Partial<ExtensionPreview> = {},
  previewId = "p1"
): InstallPreviewResponse {
  return { previewId, expiresInMs: 600_000, preview: previewOf(overrides) }
}

export function indexStatus(
  url: string,
  overrides: Partial<IndexStatus> = {}
): IndexStatus {
  return {
    subscription: { url, addedAtMs: 1 },
    insecure: url.startsWith("http://"),
    ...overrides,
  }
}

export function sourcesView(
  overrides: Partial<ExtensionSourcesView> = {}
): ExtensionSourcesView {
  return {
    indexes: [],
    npm: { effectiveUrl: "https://registry.npmjs.org", tokenSet: false },
    github: [],
    ...overrides,
  }
}
