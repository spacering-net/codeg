import { describe, expect, it } from "vitest"
import {
  PLUGIN_LIFECYCLE_EVENT_CHANNEL,
  PLUGIN_PUBLISHED_EVENT_CHANNEL,
  findEnabledServiceDependents,
  formatHostPluginError,
  formatServiceDependencyLabel,
  matchesPluginPublishedEventScope,
  parsePluginPublishedEvent,
  resolvePluginCapabilities,
  type HostPluginErrorMessageKey,
  type InstalledPlugin,
} from "./index"

function makeServicePlugin(
  id: string,
  options: {
    enabled?: boolean
    provides?: InstalledPlugin["manifest"]["services"]
    name?: string
  } = {}
): InstalledPlugin {
  return {
    enabled: options.enabled ?? true,
    manifest: {
      apiVersion: 2,
      id,
      name: options.name ?? id,
      version: "1.0.0",
      services: options.provides,
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
      },
    },
  }
}

describe("host-plugins services & published event bus (Wave 3E)", () => {
  it("exposes distinct lifecycle and published event channel constants", () => {
    expect(PLUGIN_LIFECYCLE_EVENT_CHANNEL).toBe("host-plugins://event")
    expect(PLUGIN_PUBLISHED_EVENT_CHANNEL).toBe("host-plugins://plugin-event")
  })

  it("parses valid host, workspace, and session published events and rejects malformed payloads", () => {
    const hostEvent = parsePluginPublishedEvent({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.ready",
      scope: "host",
      folderId: null,
      conversationId: null,
      payload: { ok: true },
      emittedAt: "2026-12-03T10:00:00Z",
    })
    expect(hostEvent).toEqual({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.ready",
      scope: "host",
      folderId: null,
      conversationId: null,
      payload: { ok: true },
      emittedAt: "2026-12-03T10:00:00Z",
    })

    const workspaceEvent = parsePluginPublishedEvent({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.summary",
      scope: "workspace",
      folderId: 7,
      conversationId: null,
      payload: { fileCount: 7, score: 14 },
      emittedAt: "2026-12-03T10:00:00Z",
    })
    expect(workspaceEvent?.scope).toBe("workspace")

    const sessionEvent = parsePluginPublishedEvent({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.turn",
      scope: "session",
      folderId: 7,
      conversationId: 42,
      payload: { turn: 1 },
      emittedAt: "2026-12-03T10:00:00Z",
    })
    expect(sessionEvent?.scope).toBe("session")

    // Invalid payloads
    expect(parsePluginPublishedEvent(null)).toBeNull()
    expect(
      parsePluginPublishedEvent({
        pluginId: "codeg.metrics-consumer",
        event: "metrics.summary",
        scope: "workspace",
        folderId: null,
        conversationId: null,
        payload: {},
        emittedAt: "2026-12-03T10:00:00Z",
      })
    ).toBeNull()
    expect(
      parsePluginPublishedEvent({
        pluginId: "codeg.metrics-consumer",
        event: "bad\nname",
        scope: "host",
        folderId: null,
        conversationId: null,
        payload: {},
        emittedAt: "2026-12-03T10:00:00Z",
      })
    ).toBeNull()
  })

  it("enforces strict pluginId, workspace folderId, and session conversationId scope isolation", () => {
    const workspaceEvent = parsePluginPublishedEvent({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.summary",
      scope: "workspace",
      folderId: 7,
      conversationId: null,
      payload: { fileCount: 7, score: 14 },
      emittedAt: "2026-12-03T10:00:00Z",
    })!

    expect(
      matchesPluginPublishedEventScope(workspaceEvent, {
        pluginId: "codeg.metrics-consumer",
        folderId: 7,
      })
    ).toBe(true)
    expect(
      matchesPluginPublishedEventScope(workspaceEvent, {
        pluginId: "codeg.metrics-consumer",
        folderId: 8,
      })
    ).toBe(false)
    expect(
      matchesPluginPublishedEventScope(workspaceEvent, {
        pluginId: "other.plugin",
        folderId: 7,
      })
    ).toBe(false)

    const sessionEvent = parsePluginPublishedEvent({
      pluginId: "codeg.metrics-consumer",
      event: "metrics.turn",
      scope: "session",
      folderId: 7,
      conversationId: 42,
      payload: {},
      emittedAt: "2026-12-03T10:00:00Z",
    })!

    expect(
      matchesPluginPublishedEventScope(sessionEvent, {
        pluginId: "codeg.metrics-consumer",
        folderId: 7,
        conversationId: 42,
      })
    ).toBe(true)
    expect(
      matchesPluginPublishedEventScope(sessionEvent, {
        pluginId: "codeg.metrics-consumer",
        folderId: 8,
        conversationId: 42,
      })
    ).toBe(false)
    expect(
      matchesPluginPublishedEventScope(sessionEvent, {
        pluginId: "codeg.metrics-consumer",
        folderId: 7,
        conversationId: 99,
      })
    ).toBe(false)
  })

  it("formats services.requires with minVersion and P1-5 pinned providerPluginId", () => {
    expect(formatServiceDependencyLabel({ service: "workspace.metrics" })).toBe(
      "workspace.metrics"
    )
    expect(
      formatServiceDependencyLabel({
        service: "workspace.metrics",
        minVersion: 2,
      })
    ).toBe("workspace.metrics >= v2")
    expect(
      formatServiceDependencyLabel({
        service: "workspace.metrics",
        minVersion: 2,
        providerPluginId: "codeg.metrics-provider",
      })
    ).toBe("workspace.metrics >= v2 (codeg.metrics-provider)")
    expect(
      formatServiceDependencyLabel({
        service: "workspace.metrics",
        providerPluginId: "codeg.metrics-provider",
      })
    ).toBe("workspace.metrics (codeg.metrics-provider)")

    const caps = resolvePluginCapabilities(undefined, {
      services: {
        provides: [
          { name: "workspace.metrics", version: 2, methods: ["summarize"] },
        ],
        requires: [
          {
            service: "core.git",
            minVersion: 1,
            providerPluginId: "codeg.git-provider",
          },
        ],
      },
    })
    expect(caps.servicesProvided).toEqual(["workspace.metrics v2"])
    expect(caps.servicesRequired).toEqual(["core.git (codeg.git-provider)"])
  })

  it("finds transitive enabled strong dependents while respecting optional deps and P1-5 providerPluginId", () => {
    const provider = makeServicePlugin("codeg.metrics-provider", {
      provides: {
        provides: [
          { name: "workspace.metrics", version: 1, methods: ["summarize"] },
        ],
      },
    })
    const directConsumer = makeServicePlugin("codeg.metrics-consumer", {
      provides: {
        provides: [{ name: "workspace.report", version: 1, methods: ["run"] }],
        requires: [
          {
            service: "workspace.metrics",
            providerPluginId: "codeg.metrics-provider",
          },
        ],
      },
    })
    const transitiveConsumer = makeServicePlugin("codeg.report-viewer", {
      provides: {
        requires: [{ service: "workspace.report" }],
      },
    })
    const optionalConsumer = makeServicePlugin("codeg.optional-consumer", {
      provides: {
        requires: [{ service: "workspace.metrics", optional: true }],
      },
    })
    const pinnedElsewhere = makeServicePlugin("codeg.other-pinned", {
      provides: {
        requires: [
          {
            service: "workspace.metrics",
            providerPluginId: "acme.other-provider",
          },
        ],
      },
    })

    const dependents = findEnabledServiceDependents(
      [
        provider,
        directConsumer,
        transitiveConsumer,
        optionalConsumer,
        pinnedElsewhere,
      ],
      "codeg.metrics-provider"
    )
    expect(dependents.map((p) => p.manifest.id)).toEqual([
      "codeg.metrics-consumer",
      "codeg.report-viewer",
    ])
  })

  it("formats structured service conflict and missing/incompatible dependency errors", () => {
    const translate = (
      key: HostPluginErrorMessageKey,
      params?: Record<string, string | number>
    ) => `${key}:${JSON.stringify(params ?? {})}`

    expect(
      formatHostPluginError(
        {
          code: "already_exists",
          message: "conflict",
          i18n_params: {
            service: "workspace.metrics",
            providerId: "codeg.metrics-provider",
          },
        },
        translate
      )
    ).toBe(
      'serviceConflict:{"service":"workspace.metrics","providerId":"codeg.metrics-provider"}'
    )

    expect(
      formatHostPluginError(
        {
          code: "dependency_missing",
          message: "missing",
          i18nParams: {
            missingServices: "workspace.metrics",
            incompatibleServices: "core.git >= v2",
          },
        },
        translate
      )
    ).toBe(
      'servicesMissingAndIncompatible:{"missingServices":"workspace.metrics","incompatibleServices":"core.git >= v2"}'
    )
  })
})
