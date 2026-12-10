"use client"

/**
 * The pieces the extension rows, the detail and the dialogs share: how a
 * source, a status, the official center's word, a runtime, a grant and a
 * high-impact ability are worded, and the blocks that list grants and grant
 * changes.
 *
 * Extension text (titles, tool descriptions) is untrusted: it is rendered as
 * text only.
 */

import { useCallback, useSyncExternalStore } from "react"
import { Puzzle, ShieldAlert } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { MachineText } from "@/components/harness/machine-text"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  Capability,
  ExecutionSurface,
  ExtensionListItem,
  ExtensionStatus,
  GrantDiff,
  GrantItem,
  GrantSet,
  HighImpact,
  HookEvent,
  InstanceId,
  RuntimeMode,
  RuntimeState,
  SourceView,
  SrnStatus,
} from "@/lib/extensions/types.gen"
import { formatBytes } from "@/lib/harness/display"
import { cn } from "@/lib/utils"
import { useExtensionsStore } from "@/stores/extensions-store"
import { EXTENSIONS_LIST } from "./extensions-state"

// ---------------------------------------------------------------------------
// Message keys for wire values (a value this build does not know is shown
// as it is)
// ---------------------------------------------------------------------------

const CAPABILITY_KEYS = {
  "conversations:read": "conversationsRead",
  "conversations:write": "conversationsWrite",
  "permissions:respond": "permissionsRespond",
  "folders:read": "foldersRead",
  "tasks:read": "tasksRead",
  "tasks:write": "tasksWrite",
  "automations:read": "automationsRead",
  "automations:write": "automationsWrite",
  notify: "notify",
  "agents:read": "agentsRead",
  "usage:read": "usageRead",
  "hooks:session": "hooksSession",
  "hooks:prompt": "hooksPrompt",
  "hooks:permission": "hooksPermission",
  "hooks:hostTool": "hooksHostTool",
  "events:session": "eventsSession",
  "events:turn": "eventsTurn",
  "events:tool": "eventsTool",
  "events:permission": "eventsPermission",
  "events:task": "eventsTask",
  "events:automation": "eventsAutomation",
  "events:git": "eventsGit",
  "events:conversation": "eventsConversation",
  // Phase two (ext-contract-v2).
  "timeline:write": "timelineWrite",
  "hooks:workspace": "hooksWorkspace",
  "events:workspace": "eventsWorkspace",
} as const satisfies Record<Capability, string>

type CapabilityKey = (typeof CAPABILITY_KEYS)[Capability]

const HOOK_KEYS = {
  "session.open.before": "sessionOpen",
  "prompt.before": "prompt",
  "permission.request": "permission",
  "hostTool.before": "hostTool",
  // Phase two (ext-contract-v2).
  "worktree.create.before": "worktreeCreate",
  "workspace.open.before": "workspaceOpen",
  "conversation.create.before": "conversationCreate",
} as const satisfies Record<HookEvent, string>

type HookKey = (typeof HOOK_KEYS)[HookEvent]

const SURFACES: readonly ExecutionSurface[] = [
  "runtime",
  "frameUi",
  "mcp",
  "agents",
  "tools",
]

const HIGH_IMPACT: readonly HighImpact[] = [
  "runsCode",
  "answersPermissions",
  "rewritesPrompts",
  "addsAgentTools",
]

function capabilityKey(value: string): CapabilityKey | null {
  return (CAPABILITY_KEYS as Record<string, CapabilityKey>)[value] ?? null
}

function hookKey(value: string): HookKey | null {
  return (HOOK_KEYS as Record<string, HookKey>)[value] ?? null
}

function knownSurface(value: string): ExecutionSurface | null {
  return SURFACES.find((surface) => surface === value) ?? null
}

function knownHighImpact(value: string): HighImpact | null {
  return HIGH_IMPACT.find((ability) => ability === value) ?? null
}

/** `9f2c…e41a`: enough of a hash to tell two apart. */
export function shortHash(value: string): string {
  return value.length > 12 ? `${value.slice(0, 4)}…${value.slice(-4)}` : value
}

// ---------------------------------------------------------------------------
// Wording
// ---------------------------------------------------------------------------

/** The words for everything an extension row or dialog says about it. */
export function useExtensionLabels() {
  const t = useTranslations("extensions.U1")
  const locale = useLocale()

  const capability = (value: Capability): string => {
    const key = capabilityKey(value)
    return key ? t(`capabilities.${key}`) : value
  }

  const hook = (value: HookEvent): string => {
    const key = hookKey(value)
    return key ? t(`hooks.${key}`) : value
  }

  const surface = (value: ExecutionSurface): string => {
    const known = knownSurface(value)
    return known ? t(`surfaces.${known}`) : value
  }

  const highImpact = (value: HighImpact): string => {
    const known = knownHighImpact(value)
    return known ? t(`highImpact.${known}`) : value
  }

  /** "From npm", "Official extension center", "From index ACME". */
  const source = (view: SourceView): string => {
    if (view.official) return t("source.official")
    switch (view.kind) {
      case "npm":
        return t("source.npm")
      case "github":
        return t("source.github")
      case "directory":
      case "dir":
        return t("source.directory")
      case "archive":
        return t("source.archive")
      case "index":
        return t("source.index", { name: view.index ?? view.spec })
      case "dev":
        return t("source.dev")
      case "srn":
        return t("source.official")
      default:
        return t("source.other", { kind: view.kind })
    }
  }

  /** The same channel, named bare for a row already labelled "Installed
   *  from": "npm", "Codeg's official extension center", "Index ACME". */
  const channel = (view: SourceView): string => {
    if (view.official) return t("channel.official")
    switch (view.kind) {
      case "npm":
        return t("channel.npm")
      case "github":
        return t("channel.github")
      case "directory":
      case "dir":
        return t("channel.directory")
      case "archive":
        return t("channel.archive")
      case "index":
        return t("channel.index", { name: view.index ?? view.spec })
      case "dev":
        return t("channel.dev")
      case "srn":
        return t("channel.official")
      default:
        return view.kind
    }
  }

  /** Whether Codeg reviewed it: `null` for an official install whose
   *  approval is not known. */
  const review = (
    view: SourceView,
    approved: boolean | null | undefined
  ): string | null => {
    if (!view.official) return t("source.notReviewed")
    if (approved === true) return t("source.approved")
    if (approved === false) return t("source.notApproved")
    return null
  }

  /** What the official center last said of an official extension's
   *  revision (shown only: it never stops the extension). */
  const srnStatus = (value: SrnStatus): string => {
    switch (value.kind) {
      case "notChecked":
        return t("srnStatus.notChecked")
      case "ok":
        return t("srnStatus.ok")
      case "itemUnavailable":
        return t("srnStatus.itemUnavailable")
      case "revisionWithdrawn":
        return t("srnStatus.revisionWithdrawn")
      case "approvalWithdrawn":
        return t("srnStatus.approvalWithdrawn")
      case "consentMismatch":
        return t("srnStatus.consentMismatch")
      case "advisory":
        return t("srnStatus.advisory", { id: value.id })
      default:
        return t("status.unknown")
    }
  }

  /** What the runtime is doing, for an active extension. */
  const runtime = (state: RuntimeState): string => {
    switch (state.kind) {
      case "notRunning":
        return t("runtime.notRunning")
      case "starting":
        return t("runtime.starting")
      case "running":
        return t("runtime.running")
      case "restarting":
        return t("runtime.restarting", { attempt: state.attempt })
      case "stopping":
        return t("runtime.stopping")
      case "errored":
        return t("runtime.errored", { message: state.message })
      case "needsNode":
        return state.found
          ? t("runtime.needsNodeFound", {
              required: state.required,
              found: state.found,
            })
          : t("runtime.needsNode", { required: state.required })
      default:
        return t("runtime.unknown")
    }
  }

  const mode = (value: RuntimeMode): string =>
    value === "resident" ? t("mode.resident") : t("mode.onDemand")

  /** The one status a row says (`ExtensionStatus`, 13 kinds). */
  const status = (
    value: ExtensionStatus,
    item: Pick<ExtensionListItem, "runtime" | "switchingTo" | "runsCode">
  ): string => {
    switch (value.kind) {
      case "pendingCleanup":
        return t("status.pendingCleanup")
      case "switching":
        return item.switchingTo
          ? t("status.switchingTo", { version: item.switchingTo })
          : t("status.switching")
      case "stopping":
        return t("status.stopping")
      case "needsNewerCodeg":
        return t("status.needsNewerCodeg", { required: value.required })
      case "unsupportedPlatform":
        return t("status.unsupportedPlatform")
      case "pausedForDevLink":
        return t("status.pausedForDevLink")
      case "disabled":
        return t("status.disabled")
      case "settingsNeedRepair":
        return t("status.settingsNeedRepair")
      case "needsNode":
        return value.found
          ? t("status.needsNodeFound", {
              required: value.required,
              found: value.found,
            })
          : t("status.needsNode", { required: value.required })
      case "errored":
        return t("status.errored", { message: value.message })
      case "active":
        // One without a process (a theme, a declarative panel) is simply
        // on: "not running" would read as a fault.
        // Code that starts on demand is idle, not "not running"; the bare
        // runtime word stays for the logs.
        if (!item.runsCode) return t("status.on")
        return item.runtime.kind === "notRunning"
          ? t("runtime.idle")
          : runtime(item.runtime)
      default:
        return t("status.unknown")
    }
  }

  const grantItem = (item: GrantItem): string => {
    switch (item.kind) {
      case "capability":
        return capability(item.capability)
      case "hook":
        return hook(item.event)
      case "event":
        return t("grants.eventItem", { name: item.event })
      case "execution":
        return surface(item.surface)
      case "mcp":
        return t("grants.mcpItem", { id: item.id })
      case "agent":
        return t("grants.agentItem", { id: item.id })
      case "tool":
        return t("grants.toolItem", { id: item.id })
      default:
        return t("grants.otherItem")
    }
  }

  const bytes = (value: number): string => formatBytes(value, locale)

  return {
    capability,
    hook,
    surface,
    highImpact,
    source,
    channel,
    review,
    srnStatus,
    runtime,
    mode,
    status,
    grantItem,
    bytes,
  }
}

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

/**
 * An extension's icon: the package image the backend inlined as a data URL;
 * else, while the extension is active, its manifest icon as the
 * contributions snapshot has it (a Lucide icon name, which the list item
 * does not carry); else a puzzle piece.
 */
export function ExtensionTile({
  icon,
  instance,
  className,
}: {
  icon?: string | null
  /** The extension, to find its manifest icon among the active ones. */
  instance?: InstanceId
  className?: string
}) {
  const contributions = useExtensionsStore((state) =>
    instance === undefined ? null : (state.extensions.get(instance) ?? null)
  )
  // Only an inline image: a link would be fetched from wherever it points.
  if (icon && icon.startsWith("data:image/")) {
    return (
      // eslint-disable-next-line @next/next/no-img-element -- a data URL
      <img src={icon} alt="" aria-hidden="true" className={className} />
    )
  }
  if (contributions?.icon) {
    return (
      <ExtensionIcon
        icon={contributions.icon}
        extension={contributions}
        fallback={Puzzle}
        className={className}
      />
    )
  }
  return <Puzzle aria-hidden="true" className={className} />
}

/** "From npm · Not officially reviewed", or the official channel. */
export function SourceLabel({
  source,
  approved,
  className,
}: {
  source: SourceView
  /** Official channel: whether a maintainer approved the revision. */
  approved?: boolean | null
  className?: string
}) {
  const labels = useExtensionLabels()
  const review = labels.review(source, approved)
  return (
    <span className={cn("min-w-0", className)}>
      {labels.source(source)}
      {review ? ` · ${review}` : null}
    </span>
  )
}

/** Whether the official center's word on a revision is worth a mark: not
 *  when it is fine or not heard yet. */
export function srnStatusIsAbnormal(
  status: SrnStatus | null | undefined
): boolean {
  return !!status && status.kind !== "ok" && status.kind !== "notChecked"
}

/** A small warning mark for what the official center said, only when it is
 *  not normal; nothing for a self-installed extension. */
export function SrnStatusMark({
  status,
}: {
  status: SrnStatus | null | undefined
}) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  if (!status || !srnStatusIsAbnormal(status)) return null
  const text = labels.srnStatus(status)
  return (
    <span
      title={`${text} · ${t("srnStatus.shownOnly")}`}
      className="inline-flex shrink-0 text-tone-warning"
    >
      <ShieldAlert role="img" aria-label={text} className="size-3" />
    </span>
  )
}

/** The high-impact abilities, each a warning mark. */
export function HighImpactMarks({
  abilities,
  size = "md",
  className,
}: {
  abilities: readonly HighImpact[]
  size?: "sm" | "md"
  className?: string
}) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  if (abilities.length === 0) return null
  return (
    <ul
      aria-label={t("highImpact.label")}
      className={cn("flex min-w-0 flex-wrap gap-1.5", className)}
    >
      {abilities.map((ability) => (
        <li key={ability} className="min-w-0">
          <DiscoverMark tone="warning" size={size}>
            {labels.highImpact(ability)}
          </DiscoverMark>
        </li>
      ))}
    </ul>
  )
}

function GrantGroup({
  title,
  children,
}: {
  title: string
  children: React.ReactNode
}) {
  return (
    <div className="min-w-0 space-y-1.5">
      <h4 className="text-xs font-medium text-muted-foreground">{title}</h4>
      <ul className="min-w-0 space-y-1 text-sm">{children}</ul>
    </div>
  )
}

function Code({ children }: { children: React.ReactNode }) {
  return (
    <code className="rounded bg-muted px-1 py-0.5 font-mono text-2xs text-muted-foreground">
      {children}
    </code>
  )
}

/** Everything a grant set allows, worded, with each raw name beside it. */
export function GrantList({ grants }: { grants: GrantSet }) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  const text = useExtensionText()
  const capabilities = grants.capabilities ?? []
  const hooks = grants.hooks ?? []
  const events = grants.events ?? []
  const execution = grants.execution ?? []
  const mcp = grants.mcp ?? []
  const agents = grants.agents ?? []
  const tools = grants.tools ?? []
  const empty =
    capabilities.length +
      hooks.length +
      events.length +
      execution.length +
      mcp.length +
      agents.length +
      tools.length ===
    0
  if (empty) {
    return <p className="text-sm text-muted-foreground">{t("grants.none")}</p>
  }
  return (
    <div className="min-w-0 space-y-3">
      {capabilities.length > 0 && (
        <GrantGroup title={t("grants.capabilities")}>
          {capabilities.map((capability) => (
            <li
              key={capability}
              className="flex min-w-0 flex-wrap items-baseline gap-x-2"
            >
              <span className="min-w-0">{labels.capability(capability)}</span>
              <Code>{capability}</Code>
            </li>
          ))}
        </GrantGroup>
      )}
      {hooks.length > 0 && (
        <GrantGroup title={t("grants.hooks")}>
          {hooks.map((event) => (
            <li
              key={event}
              className="flex min-w-0 flex-wrap items-baseline gap-x-2"
            >
              <span className="min-w-0">{labels.hook(event)}</span>
              <Code>{event}</Code>
            </li>
          ))}
        </GrantGroup>
      )}
      {events.length > 0 && (
        <GrantGroup title={t("grants.events")}>
          <li className="flex min-w-0 flex-wrap gap-1.5">
            {events.map((event) => (
              <Code key={event}>{event}</Code>
            ))}
          </li>
        </GrantGroup>
      )}
      {execution.length > 0 && (
        <GrantGroup title={t("grants.execution")}>
          <li className="min-w-0">
            {execution.map((surface) => labels.surface(surface)).join(" · ")}
          </li>
        </GrantGroup>
      )}
      {mcp.length > 0 && (
        <GrantGroup title={t("grants.mcp")}>
          {mcp.map((server) => (
            <li key={server.id} className="min-w-0 space-y-0.5">
              <span className="font-medium">{server.id}</span>
              <div className="text-xs text-muted-foreground">
                <MachineText>
                  {[server.command, ...(server.args ?? [])].join(" ")}
                </MachineText>
              </div>
              {(server.envKeys ?? []).length > 0 && (
                <div className="text-xs text-muted-foreground">
                  {t("grants.envKeys", {
                    keys: (server.envKeys ?? []).join(", "),
                  })}
                </div>
              )}
            </li>
          ))}
        </GrantGroup>
      )}
      {agents.length > 0 && (
        <GrantGroup title={t("grants.agents")}>
          {agents.map((agent) => (
            <li
              key={agent.id}
              className="flex min-w-0 flex-wrap items-baseline gap-x-2"
            >
              <span className="font-medium">{agent.id}</span>
              <Code>{agent.distribution.kind}</Code>
            </li>
          ))}
        </GrantGroup>
      )}
      {tools.length > 0 && (
        <GrantGroup title={t("grants.tools")}>
          {tools.map((tool) => (
            <li key={tool.id} className="min-w-0 space-y-0.5">
              <Code>{tool.id}</Code>
              <p className="text-xs text-muted-foreground">
                {text(tool.description)}
              </p>
            </li>
          ))}
        </GrantGroup>
      )}
    </div>
  )
}

/** What changed between the grants consented to and the new ones. */
export function GrantChanges({ diff }: { diff: GrantDiff }) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  const groups: { key: string; title: string; items: GrantItem[] }[] = [
    { key: "added", title: t("grantChanges.added"), items: diff.added },
    { key: "changed", title: t("grantChanges.changed"), items: diff.changed },
    { key: "removed", title: t("grantChanges.removed"), items: diff.removed },
  ]
  const none =
    diff.added.length + diff.changed.length + diff.removed.length === 0
  return (
    <div className="min-w-0 space-y-3">
      {diff.newHighImpact.length > 0 && (
        <div className="space-y-1.5">
          <h4 className="text-xs font-medium text-muted-foreground">
            {t("grantChanges.newHighImpact")}
          </h4>
          <HighImpactMarks abilities={diff.newHighImpact} />
        </div>
      )}
      {none ? (
        <p className="text-sm text-muted-foreground">
          {t("grantChanges.none")}
        </p>
      ) : (
        groups
          .filter((group) => group.items.length > 0)
          .map((group) => (
            <GrantGroup key={group.key} title={group.title}>
              {group.items.map((item, index) => (
                <li
                  key={`${item.kind}-${index}`}
                  className={cn(
                    "min-w-0",
                    group.key === "removed" &&
                      "text-muted-foreground line-through"
                  )}
                >
                  {labels.grantItem(item)}
                </li>
              ))}
            </GrantGroup>
          ))
      )}
    </div>
  )
}

/** The listed row of `instance`, from the section's list, when there is
 *  one (outside the Harness page there is none). */
export function useListedExtension(
  instance: InstanceId
): ExtensionListItem | null {
  const view = useOptionalHarnessView()
  const slots = view?.slots ?? null
  const subscribe = useCallback(
    (listener: () => void) =>
      slots ? slots.subscribe(EXTENSIONS_LIST, listener) : () => {},
    [slots]
  )
  const read = useCallback(
    () => (slots ? slots.get(EXTENSIONS_LIST) : null),
    [slots]
  )
  const list = useSyncExternalStore(subscribe, read, read)
  return list?.value?.find((item) => item.instance === instance) ?? null
}
