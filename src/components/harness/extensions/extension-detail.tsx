"use client"

/**
 * An extension's detail pane. Three places, each for one thing:
 *
 * - the header: who it is (title, review mark, id · version · channel, the
 *   description) and, at its end, what to do with the extension itself —
 *   enable or disable it, and in the menu reinstall, replace its source or
 *   uninstall it;
 * - the status strip: what its process is doing, with what to do about
 *   that (restart, logs, fill in the settings, confirm, reinstall);
 * - the tabs (about, settings, grants and contributions, logs) beside the
 *   version card (its version, updates and the update check) and the source
 *   card (channel, review, integrity, data, install time, allowed sites).
 *
 * Reads `extensions_get`. Export name and props are final.
 */

import { useEffect, useState, type ReactNode } from "react"
import dynamic from "next/dynamic"
import {
  AlertTriangle,
  ArrowRight,
  ArrowUpCircle,
  ArrowLeft,
  Check,
  ChevronDown,
  Code2,
  Loader2,
  Pause,
  Power,
  RefreshCw,
  RotateCw,
  ScrollText,
  Settings,
  ShieldCheck,
  X,
  XCircle,
} from "lucide-react"
import { useFormatter, useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { ButtonGroup } from "@/components/ui/button-group"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Skeleton } from "@/components/ui/skeleton"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import { HarnessScroller } from "@/components/harness/harness-scroller"
import {
  HARNESS_CARD_CLASS,
  HARNESS_DETAIL_CLASS,
  HARNESS_DETAIL_TILE_CLASS,
  HARNESS_DETAIL_TITLE_CLASS,
} from "@/components/harness/harness-styles"
import { MachineText } from "@/components/harness/machine-text"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { toErrorMessage } from "@/lib/app-error"
import { getOpenUrlOrigins, setOpenUrlOrigin } from "@/lib/extensions/api"
import { themeContributionTokens } from "@/lib/extensions/declarative-contributions"
import { extensionIdOf } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  Contributes,
  ExtensionDetail,
  ExtensionListItem,
  ExtensionStatus,
  InstanceId,
  PanelPlacement,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import { useExtensionActions } from "./extension-actions"
import {
  ExtensionTile,
  GrantList,
  HighImpactMarks,
  shortHash,
  useExtensionLabels,
} from "./extension-parts"
import { RowActionButton } from "./extension-row"
import {
  EXTENSION_DETAIL,
  EXTENSION_DETAIL_TAB,
  EXTENSION_UPDATE_CHECKS,
  EXTENSIONS_LIST,
  reloadExtensionDetail,
  type ExtensionDetailTab,
  type UpdateCheckState,
} from "./extensions-state"
import { ExtensionLogsPanel } from "./logs-panel"
import { ExtensionSettingsPanel } from "./settings-panel"

export interface ExtensionDetailPaneProps {
  instance: InstanceId
  /** Back to the list (narrow layouts). */
  onClose: () => void
}

/** A card of the detail: its title (and what sits at the title's end), its
 *  body, and a bar under it. One inset, 16px, all round. */
function Card({
  title,
  aside,
  footer,
  className,
  children,
}: {
  title?: string
  aside?: ReactNode
  footer?: ReactNode
  className?: string
  children: ReactNode
}) {
  return (
    <section className={cn(HARNESS_CARD_CLASS, className)}>
      {title && (
        <div className="flex min-h-6 min-w-0 items-center justify-between gap-2 px-4 pt-4">
          <h3 className="text-sm font-semibold">{title}</h3>
          {aside}
        </div>
      )}
      <div className={cn("min-w-0 px-4 pb-4", title ? "pt-3" : "pt-4")}>
        {children}
      </div>
      {footer && (
        <div className="flex min-h-11 min-w-0 items-center justify-between gap-2 border-t px-4 py-2 text-xs text-muted-foreground">
          {footer}
        </div>
      )}
    </section>
  )
}

/** One fact of the source card: a label, then its value on one line. */
function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid min-w-0 grid-cols-[3.5rem_minmax(0,1fr)] items-center gap-x-3 border-b border-dashed py-2 text-[0.8125rem] first:pt-0 last:border-b-0 last:pb-0">
      <span className="text-xs text-muted-foreground">{label}</span>
      <div className="flex min-w-0 items-center gap-2">{children}</div>
    </div>
  )
}

// Markdown is rendered by the chunk the skill previews load, only once a
// detail has a README to show.
const SkillMarkdownBody = dynamic(
  async () =>
    (await import("@/components/harness/skills/skill-markdown-body"))
      .SkillMarkdownBody,
  { ssr: false }
)

const PLACEMENT_KEYS = {
  workspace: "workspace",
  page: "page",
} as const satisfies Record<PanelPlacement, string>

/** The contributions of a manifest, one line each. */
function ContributionList({ contributes }: { contributes: Contributes }) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const lines: { key: string; main: string; note?: string }[] = []
  for (const panel of contributes.panels ?? []) {
    const where = panel.placements
      .map((placement) =>
        PLACEMENT_KEYS[placement]
          ? t(`detail.contrib.placement.${PLACEMENT_KEYS[placement]}`)
          : placement
      )
      .join(" · ")
    lines.push({
      key: `panel:${panel.id}`,
      main: t("detail.contrib.panel", { title: text(panel.title) }),
      note:
        panel.ui === "frame" ? t("detail.contrib.frameNote", { where }) : where,
    })
    if (panel.nav) {
      lines.push({
        key: `nav:${panel.id}`,
        main: t("detail.contrib.nav", { title: text(panel.title) }),
        note: panel.nav.badge ? t("detail.contrib.navBadge") : undefined,
      })
    }
  }
  for (const command of contributes.commands ?? []) {
    lines.push({
      key: `command:${command.id}`,
      main: t("detail.contrib.command", { title: text(command.title) }),
      note: command.keybinding ?? undefined,
    })
  }
  const tools = contributes.tools ?? []
  if (tools.length > 0) {
    lines.push({
      key: "tools",
      main: t("detail.contrib.tools", { count: tools.length }),
      note: tools.map((tool) => tool.id).join(" · "),
    })
  }
  const statusBar = contributes.statusBar ?? []
  if (statusBar.length > 0) {
    lines.push({
      key: "statusBar",
      main: t("detail.contrib.statusBar", { count: statusBar.length }),
    })
  }
  for (const server of contributes.mcp ?? []) {
    lines.push({
      key: `mcp:${server.id}`,
      main: t("detail.contrib.mcp", { id: server.id }),
    })
  }
  for (const agent of contributes.agents ?? []) {
    lines.push({
      key: `agent:${agent.id}`,
      main: t("detail.contrib.agent", { name: agent.name }),
    })
  }
  for (const theme of contributes.themes ?? []) {
    // A theme may style one mode only; the other keeps Codeg's own colors.
    // Counted as the appearance settings count it: the tokens Codeg applies.
    const tokens = themeContributionTokens(theme)
    const light = Object.keys(tokens.light).length > 0
    const dark = Object.keys(tokens.dark).length > 0
    const only =
      dark && !light ? "darkOnly" : light && !dark ? "lightOnly" : null
    lines.push({
      key: `theme:${theme.id}`,
      main: t("detail.contrib.theme", { title: text(theme.title) }),
      note: only ? t(`detail.contrib.${only}`) : undefined,
    })
  }
  for (const theme of contributes.terminalThemes ?? []) {
    lines.push({
      key: `terminalTheme:${theme.id}`,
      main: t("detail.contrib.terminalTheme", { title: text(theme.title) }),
    })
  }
  for (const message of contributes.quickMessages ?? []) {
    lines.push({
      key: `quickMessage:${message.id}`,
      main: t("detail.contrib.quickMessage", { title: text(message.title) }),
    })
  }
  for (const template of contributes.automationTemplates ?? []) {
    lines.push({
      key: `automation:${template.id}`,
      main: t("detail.contrib.automation", { title: text(template.title) }),
    })
  }
  const fields = contributes.settings?.fields ?? []
  if (fields.length > 0) {
    lines.push({
      key: "settings",
      main: t("detail.contrib.settings", { count: fields.length }),
      note: fields.map((field) => text(field.title) || field.key).join(" · "),
    })
  }
  if (lines.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">
        {t("detail.contrib.none")}
      </p>
    )
  }
  return (
    <ul aria-label={t("detail.contrib.title")} className="space-y-2 text-sm">
      {lines.map((line) => (
        <li key={line.key} className="min-w-0">
          <span className="font-medium">{line.main}</span>
          {line.note && (
            <span className="block text-xs break-words text-muted-foreground">
              {line.note}
            </span>
          )}
        </li>
      ))}
    </ul>
  )
}

/**
 * The web sites the extension's iframe panels open without asking
 * (`ui/openUrl`'s "always allow"), each removable. Nothing while there are
 * none.
 */
function AllowedSites({ instance }: { instance: InstanceId }) {
  const t = useTranslations("extensions.U1")
  const [origins, setOrigins] = useState<string[]>([])
  useEffect(() => {
    let live = true
    getOpenUrlOrigins(instance).then(
      (list) => {
        if (live) setOrigins(list)
      },
      // Nothing to show then; the frame's question still works.
      (error: unknown) => {
        console.debug("[Extensions] allowed sites unread:", error)
      }
    )
    return () => {
      live = false
    }
  }, [instance])
  if (origins.length === 0) return null
  const remove = (origin: string) => {
    setOpenUrlOrigin(instance, origin, false).then(setOrigins, (error) => {
      toast.error(t("detail.allowedSites.removeFailed"), {
        description: toErrorMessage(error),
      })
    })
  }
  return (
    <div className="min-w-0 space-y-1 pt-2">
      <p className="text-xs text-muted-foreground">
        {t("detail.allowedSites.label")}
      </p>
      <ul aria-label={t("detail.allowedSites.label")} className="space-y-0.5">
        {origins.map((origin) => (
          <li
            key={origin}
            className="flex min-w-0 items-center justify-between gap-2 text-[0.8125rem]"
          >
            <span className="min-w-0 truncate font-mono text-xs">
              <MachineText>{origin}</MachineText>
            </span>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label={t("detail.allowedSites.remove", { origin })}
              onClick={() => remove(origin)}
            >
              <X aria-hidden="true" />
            </Button>
          </li>
        ))}
      </ul>
      <p className="text-xs text-muted-foreground">
        {t("detail.allowedSites.hint")}
      </p>
    </div>
  )
}

/** The version card: the version, whether there is a newer one (and the
 *  button that updates to it), and the update check. */
function VersionCard({
  item,
  detail,
  check,
}: {
  item: ExtensionListItem
  detail: ExtensionDetail | null
  check: UpdateCheckState | null
}) {
  const t = useTranslations("extensions.U1")
  const format = useFormatter()
  const labels = useExtensionLabels()
  const actions = useExtensionActions()
  // Staging the newer revision (fetching and checking it) comes before its
  // dialog and can take a while: the button says it is at work meanwhile.
  const [staging, setStaging] = useState(false)
  const day = (ms: number) =>
    format.dateTime(new Date(ms), { month: "short", day: "numeric" })

  if (item.dev) {
    return (
      <Card
        title={t("version.title")}
        aside={
          <DiscoverMark tone="info" size="sm">
            <Code2 aria-hidden="true" />
            {t("row.devLink")}
          </DiscoverMark>
        }
        footer={<span>{t("version.devNoCheck")}</span>}
      >
        <p className="text-[1.375rem] leading-7 font-semibold tracking-tight tabular-nums">
          {t("row.version", { version: item.version })}
        </p>
        <p className="mt-0.5 text-xs text-muted-foreground">
          {t("version.devHint")}
        </p>
      </Card>
    )
  }

  const switching = item.status.kind === "switching"
  // The settled result is the list row's: the backend drops a check of an
  // install since updated or moved to another source, and the list is read
  // again after every check. The check's own state only says that it is
  // running or why it failed.
  const latest = item.update ?? null
  const available = latest?.kind === "available" ? latest : null
  const checking = check?.phase === "checking"
  const target = switching
    ? (item.switchingTo ?? null)
    : (available?.version ?? null)
  const installedAt = detail?.installedAtMs ?? null

  const badge = switching ? (
    <DiscoverMark tone="info" size="sm">
      <Loader2 aria-hidden="true" className="animate-spin" />
      {t("version.updating")}
    </DiscoverMark>
  ) : available ? (
    <DiscoverMark tone="info" size="sm">
      <ArrowUpCircle aria-hidden="true" />
      {t("version.available")}
    </DiscoverMark>
  ) : latest?.kind === "upToDate" ? (
    <DiscoverMark tone="success" size="sm">
      <Check aria-hidden="true" />
      {t("version.latest")}
    </DiscoverMark>
  ) : latest?.kind === "pinned" ? (
    <DiscoverMark size="sm">{t("version.pinned")}</DiscoverMark>
  ) : null

  // A source that does not tell of updates is not offered a check.
  const checkable = latest?.kind !== "pinned" && latest?.kind !== "notChecked"
  const checkedAt = item.updateCheckedAtMs
  const footer = (
    <>
      <span role="status" className="min-w-0 truncate">
        {checking
          ? t("detail.updates.checking")
          : check?.phase === "error"
            ? t("detail.updates.failed", { message: check.message ?? "" })
            : latest?.kind === "pinned"
              ? t("detail.updates.pinned")
              : latest?.kind === "notChecked"
                ? t("detail.updates.notChecked")
                : checkedAt != null
                  ? t("detail.updates.checkedAt", {
                      time: format.relativeTime(
                        new Date(checkedAt),
                        new Date()
                      ),
                    })
                  : t("detail.updates.never")}
      </span>
      {checkable && (
        // Outlined, not ghost: its edge is the card's inset, at rest and on
        // hover alike.
        <Button
          type="button"
          variant="outline"
          size="xs"
          className="shrink-0 max-md:h-9"
          disabled={checking || switching}
          onClick={() => void actions.checkUpdates(item)}
        >
          {checking ? (
            <Loader2 aria-hidden="true" className="animate-spin" />
          ) : (
            <RefreshCw aria-hidden="true" />
          )}
          {t("actions.checkUpdates")}
        </Button>
      )}
    </>
  )

  if (available || switching) {
    return (
      <Card title={t("version.title")} aside={badge} footer={footer}>
        <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_1rem_minmax(0,1fr)] items-center gap-2 rounded-lg bg-muted/60 p-3">
          <div className="min-w-0">
            <p className="text-xs text-muted-foreground">
              {t("version.current")}
            </p>
            <p className="truncate text-lg leading-6 font-semibold tabular-nums">
              {t("row.version", { version: item.version })}
            </p>
            {installedAt != null && (
              <p className="truncate text-xs text-muted-foreground">
                {t("version.installedOn", { date: day(installedAt) })}
              </p>
            )}
          </div>
          <ArrowRight
            aria-hidden="true"
            className="size-4 text-muted-foreground rtl:rotate-180"
          />
          <div className="min-w-0">
            <p className="text-xs text-muted-foreground">{t("version.next")}</p>
            <p className="truncate text-lg leading-6 font-semibold text-tone-info tabular-nums">
              {target
                ? t("row.version", { version: target })
                : t("version.newer")}
            </p>
          </div>
        </div>
        <p className="mt-3 text-xs text-muted-foreground">
          {t("version.updateHint")}
        </p>
        <Button
          type="button"
          size="sm"
          className="mt-3 w-full max-md:h-10"
          disabled={switching || staging}
          onClick={() => {
            setStaging(true)
            void actions.update(item).finally(() => setStaging(false))
          }}
        >
          {switching || staging ? (
            <Loader2 aria-hidden="true" className="animate-spin" />
          ) : (
            <ArrowUpCircle aria-hidden="true" />
          )}
          {switching
            ? labels.status(item.status, item)
            : target
              ? t("version.updateTo", { version: target })
              : t("version.update")}
        </Button>
      </Card>
    )
  }

  const facts = [
    detail?.srn
      ? t("version.revision", { revision: detail.srn.revision })
      : null,
    installedAt != null
      ? t("version.installedOn", { date: day(installedAt) })
      : null,
  ].filter((fact): fact is string => fact !== null)
  return (
    <Card title={t("version.title")} aside={badge} footer={footer}>
      <p className="text-[1.375rem] leading-7 font-semibold tracking-tight tabular-nums">
        {t("row.version", { version: item.version })}
      </p>
      {facts.length > 0 && (
        <p className="mt-0.5 text-xs text-muted-foreground">
          {facts.join(" · ")}
        </p>
      )}
    </Card>
  )
}

/** Where it came from: channel, review, integrity, data, install time and
 *  the sites its panels may open. */
function SourceCard({
  item,
  detail,
}: {
  item: ExtensionListItem
  detail: ExtensionDetail | null
}) {
  const t = useTranslations("extensions.U1")
  const format = useFormatter()
  const labels = useExtensionLabels()
  const review = labels.review(item.source, item.approved)
  const where = detail?.srn
    ? detail.srn.itemRef
    : item.dev
      ? item.dev.path
      : item.source.spec
  const integrity = detail?.integrity ?? null
  const hash = detail?.contentSha256 ?? null
  return (
    <Card title={t("detail.source")}>
      <Row label={t("detail.channel")}>
        <span
          title={where}
          className="min-w-0 truncate font-mono text-xs"
          data-detail-channel=""
        >
          {where}
        </span>
      </Row>
      {review && !item.dev && (
        <Row label={t("detail.review")}>
          <span
            className={cn(
              "min-w-0 truncate",
              item.source.official && item.approved === true
                ? "text-tone-success"
                : "text-tone-warning"
            )}
          >
            {review}
          </span>
        </Row>
      )}
      {integrity && (
        <Row label={t("detail.integrity.label")}>
          {integrity.kind === "notChecked" ? (
            <span className="min-w-0 flex-1 truncate text-muted-foreground">
              {t("detail.integrity.devShort")}
            </span>
          ) : (
            <span
              title={hash ?? undefined}
              className="min-w-0 flex-1 truncate font-mono text-xs"
            >
              {hash ? shortHash(hash) : null}
            </span>
          )}
          {integrity.kind === "intact" ? (
            <DiscoverMark tone="success" size="sm">
              <Check aria-hidden="true" />
              {t("detail.integrity.intactShort")}
            </DiscoverMark>
          ) : integrity.kind === "tampered" ? (
            <DiscoverMark tone="danger" size="sm">
              <span title={integrity.message}>
                {t("detail.integrity.tamperedShort")}
              </span>
            </DiscoverMark>
          ) : (
            <DiscoverMark size="sm">
              {t("detail.integrity.notCheckedShort")}
            </DiscoverMark>
          )}
        </Row>
      )}
      {detail?.dataBytes != null && (
        <Row label={t("detail.data")}>
          <span className="tabular-nums">{labels.bytes(detail.dataBytes)}</span>
        </Row>
      )}
      {detail?.installedAtMs != null && (
        <Row label={t("detail.installedAt")}>
          <span className="min-w-0 truncate">
            {format.dateTime(new Date(detail.installedAtMs), {
              dateStyle: "medium",
              timeStyle: "short",
            })}
          </span>
        </Row>
      )}
      <AllowedSites instance={item.instance} />
    </Card>
  )
}

type StripTone = "success" | "neutral" | "warning" | "danger" | "info"

const STRIP_CLASS: Record<StripTone, string> = {
  success: "",
  neutral: "",
  info: "",
  warning: "border-tone-warning/30 bg-tone-warning/5",
  danger: "border-tone-danger/30 bg-tone-danger/5",
}

const STRIP_ICON_CLASS: Record<StripTone, string> = {
  success: "bg-tone-success/10 text-tone-success",
  neutral: "bg-muted text-muted-foreground",
  info: "bg-tone-info/10 text-tone-info",
  warning: "bg-tone-warning/15 text-tone-warning",
  danger: "bg-tone-danger/10 text-tone-danger",
}

/** The statuses that outrank changed files (the backend's `status_of`
 *  order): a row saying one of these keeps it over the detail's "tampered". */
const ABOVE_TAMPERED = new Set<ExtensionStatus["kind"]>([
  "pendingCleanup",
  "switching",
  "stopping",
  "suspended",
])

/** What the extension's process is doing, and what to do about it. */
function StatusStrip({
  item,
  detail,
  tab,
  onTab,
}: {
  item: ExtensionListItem
  detail: ExtensionDetail | null
  tab: ExtensionDetailTab
  onTab: (tab: ExtensionDetailTab) => void
}) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  const actions = useExtensionActions()
  const instance = item.instance

  // No process, no Logs tab: a declarative extension can still be errored.
  const logsButton = (label: string) =>
    tab === "logs" || !item.runsCode ? null : (
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="max-md:h-10"
        onClick={() => onTab("logs")}
      >
        <ScrollText aria-hidden="true" />
        {label}
      </Button>
    )
  const restartButton = (
    <Button
      type="button"
      variant="outline"
      size="sm"
      className="max-md:h-10"
      onClick={() => void actions.restart(instance)}
    >
      <RotateCw aria-hidden="true" />
      {t("actions.restart")}
    </Button>
  )
  const dot = <span className="size-2 rounded-full bg-current" />
  const hollow = (
    <span className="size-2.5 rounded-full border-2 border-current" />
  )
  const spinner = <Loader2 className="size-4 animate-spin" />
  const mode = item.runtimeMode
    ? item.runtimeMode === "resident"
      ? t("strip.resident")
      : t("strip.onDemand")
    : null

  let tone: StripTone = "neutral"
  let glyph: ReactNode = dot
  let title = labels.status(item.status, item)
  let meta: string | null = null
  let buttons: ReactNode = null

  const status = item.status
  if (item.dev?.consentRequired) {
    tone = "warning"
    glyph = <AlertTriangle className="size-4" />
    title = t("dev.consentRequired")
    buttons = <RowActionButton item={item} action="confirmDev" />
  } else if (status.kind === "active") {
    const runtime = item.runtime
    if (!item.runsCode) {
      tone = "success"
      glyph = <Check className="size-4" />
      title = t("status.on")
      meta = t("strip.noCode")
    } else if (runtime.kind === "running") {
      tone = "success"
      title = t("runtime.running")
      meta = [
        mode,
        runtime.pid != null ? t("strip.pid", { pid: runtime.pid }) : null,
        item.dev?.watching ? t("strip.watching") : null,
      ]
        .filter(Boolean)
        .join(" · ")
      buttons = (
        <>
          {restartButton}
          {logsButton(t("actions.logs"))}
        </>
      )
    } else if (runtime.kind === "notRunning") {
      glyph = hollow
      title =
        item.runtimeMode === "onDemand"
          ? t("badge.idle")
          : t("runtime.notRunning")
      meta = item.runtimeMode === "onDemand" ? t("strip.idleHint") : mode
      buttons = logsButton(t("actions.logs"))
    } else if (runtime.kind === "errored") {
      tone = "danger"
      glyph = <XCircle className="size-4" />
      title = t("badge.errored")
      meta = runtime.message
      buttons = (
        <>
          {logsButton(t("strip.viewLogs"))}
          {restartButton}
        </>
      )
    } else if (runtime.kind === "needsNode") {
      tone = "warning"
      glyph = <AlertTriangle className="size-4" />
      title = labels.runtime(runtime)
    } else {
      tone = "info"
      glyph = spinner
      title = labels.runtime(runtime)
      meta = mode
      buttons = logsButton(t("actions.logs"))
    }
  } else {
    switch (status.kind) {
      case "disabled":
        glyph = <Pause className="size-4" />
        meta = item.runsCode
          ? t("strip.disabledHint")
          : t("strip.disabledNoCodeHint")
        break
      case "settingsNeedRepair":
        tone = "warning"
        glyph = <AlertTriangle className="size-4" />
        title = t("strip.needsSettings")
        meta = t("strip.needsSettingsHint")
        buttons =
          tab === "settings" ? null : (
            <Button
              type="button"
              size="sm"
              className="max-md:h-10"
              onClick={() => onTab("settings")}
            >
              <Settings aria-hidden="true" />
              {t("strip.fill")}
            </Button>
          )
        break
      case "errored":
        tone = "danger"
        glyph = <XCircle className="size-4" />
        title = t("badge.errored")
        meta = status.message
        buttons = (
          <>
            {logsButton(t("strip.viewLogs"))}
            {restartButton}
          </>
        )
        break
      case "tampered":
        tone = "danger"
        glyph = <XCircle className="size-4" />
        meta =
          detail?.integrity.kind === "tampered"
            ? detail.integrity.message
            : null
        buttons = <RowActionButton item={item} action="reinstall" />
        break
      case "switching":
      case "pendingCleanup":
      case "stopping":
        tone = "info"
        glyph = spinner
        break
      case "pausedForDevLink":
        glyph = <Pause className="size-4" />
        break
      default:
        tone = "warning"
        glyph = <AlertTriangle className="size-4" />
    }
  }

  return (
    <div
      role="status"
      data-status-tone={tone}
      className={cn(
        "flex min-w-0 flex-wrap items-center gap-3 rounded-xl border bg-card px-4 py-3",
        STRIP_CLASS[tone]
      )}
    >
      <span
        aria-hidden="true"
        className={cn(
          "flex size-8 shrink-0 items-center justify-center rounded-lg",
          STRIP_ICON_CLASS[tone]
        )}
      >
        {glyph}
      </span>
      <div className="min-w-0 flex-1">
        <p
          className={cn(
            "text-sm font-semibold",
            tone === "danger" && "text-tone-danger",
            tone === "warning" && "text-tone-warning"
          )}
        >
          {title}
        </p>
        {meta && (
          <p title={meta} className="truncate text-xs text-muted-foreground">
            {meta}
          </p>
        )}
      </div>
      {buttons && (
        <div className="flex shrink-0 flex-wrap items-center gap-2">
          {buttons}
        </div>
      )}
    </div>
  )
}

/** The header's marks beside the title: the official review, or where an
 *  unreviewed install came from. */
function ReviewMark({ item }: { item: ExtensionListItem }) {
  const t = useTranslations("extensions.U1")
  if (item.dev) {
    return (
      <DiscoverMark tone="info">
        <Code2 aria-hidden="true" />
        {t("row.devLink")}
      </DiscoverMark>
    )
  }
  if (!item.source.official) {
    return <DiscoverMark>{t("source.notReviewed")}</DiscoverMark>
  }
  if (item.approved === true) {
    return (
      <DiscoverMark tone="success">
        <ShieldCheck aria-hidden="true" />
        {t("detail.reviewed")}
      </DiscoverMark>
    )
  }
  if (item.approved === false) {
    return <DiscoverMark tone="warning">{t("source.notApproved")}</DiscoverMark>
  }
  return null
}

/** What to do with the extension itself: enable or disable it, and the
 *  menu with the rest. A development link is not disabled, only unlinked. */
function HeaderActions({ item }: { item: ExtensionListItem }) {
  const t = useTranslations("extensions.U1")
  const actions = useExtensionActions()
  if (item.dev) {
    return (
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="max-md:h-10"
          >
            {t("actions.manage")}
            <ChevronDown aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          {item.dev.consentRequired && (
            <DropdownMenuItem onSelect={() => actions.confirmDev(item)}>
              {t("rowActions.confirmDev")}
            </DropdownMenuItem>
          )}
          <DropdownMenuItem
            onSelect={() => void actions.restart(item.instance)}
          >
            {t("actions.restart")}
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            variant="destructive"
            onSelect={() => void actions.unlink(item)}
          >
            {t("actions.unlink")}
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    )
  }
  const busy =
    item.status.kind === "pendingCleanup" ||
    item.status.kind === "switching" ||
    item.status.kind === "stopping"
  const on = item.enabled
  const variant = on ? "outline" : "default"
  return (
    <ButtonGroup>
      <Button
        type="button"
        variant={variant}
        size="sm"
        className="max-md:h-10"
        disabled={busy}
        onClick={() => void actions.setEnabled(item, !on)}
      >
        <Power aria-hidden="true" />
        {on ? t("actions.disable") : t("actions.enable")}
      </Button>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            variant={variant}
            size="icon-sm"
            className="max-md:size-10"
            aria-label={t("actions.more")}
          >
            <ChevronDown aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem onSelect={() => void actions.reinstall(item)}>
            {t("actions.reinstall")}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => actions.replaceSource(item)}>
            {t("actions.replaceSource")}
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            variant="destructive"
            onSelect={() => actions.uninstall(item)}
          >
            {t("actions.uninstall")}
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </ButtonGroup>
  )
}

function DetailSkeleton() {
  return (
    <div aria-hidden="true" className="space-y-3">
      <Skeleton className="h-24 w-full rounded-xl" />
      <Skeleton className="h-40 w-full rounded-xl" />
    </div>
  )
}

export function ExtensionDetailPane({
  instance,
  onClose,
}: ExtensionDetailPaneProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const labels = useExtensionLabels()
  const { slots } = useHarnessView()
  const [detailState] = useHarnessSlot(EXTENSION_DETAIL)
  const [list] = useHarnessSlot(EXTENSIONS_LIST)
  const [checks] = useHarnessSlot(EXTENSION_UPDATE_CHECKS)
  const [tabState, setTabState] = useHarnessSlot(EXTENSION_DETAIL_TAB)

  useEffect(() => {
    void reloadExtensionDetail(slots, instance)
  }, [slots, instance])

  const shown = detailState.instance === instance ? detailState : null
  const detail = shown?.value ?? null
  // The row is the fresher of the two: the list is read after every action
  // and on every change event.
  const listed =
    list.value?.find((entry) => entry.instance === instance) ??
    detail?.item ??
    null
  // Except for the files: the detail read checks them, the list does not.
  const item =
    listed &&
    detail?.item.status.kind === "tampered" &&
    !ABOVE_TAMPERED.has(listed.status.kind)
      ? { ...listed, status: detail.item.status }
      : listed
  const id = extensionIdOf(instance)
  const check = checks[id] ?? null

  const fields = detail?.manifest.contributes?.settings?.fields ?? []
  // Nothing to set (a theme, say): no Settings tab. Until the detail is in,
  // the fields are not known; when it could not be read, the tab stays (the
  // form reads the settings on its own).
  const hasSettings =
    item !== null &&
    (item.autoAnswerPermissions != null ||
      fields.length > 0 ||
      item.status.kind === "settingsNeedRepair" ||
      shown?.phase === "error")
  const waitsForSettings = item?.status.kind === "settingsNeedRepair"
  const firstTab: ExtensionDetailTab = waitsForSettings ? "settings" : "about"
  const tabs: ExtensionDetailTab[] = [
    "about",
    ...(hasSettings ? (["settings"] as const) : []),
    "grants",
    ...(item?.runsCode ? (["logs"] as const) : []),
  ]
  const pinned = tabState?.instance === instance ? tabState.tab : null
  const tab: ExtensionDetailTab =
    pinned && tabs.includes(pinned) ? pinned : firstTab

  // The tab an extension opens on is kept for it: settings saved that let a
  // waiting extension start do not move the page away from them.
  const known = item !== null
  useEffect(() => {
    if (!known) return
    setTabState((prev) =>
      prev?.instance === instance ? prev : { instance, tab: firstTab }
    )
    // Only when another extension opens (or its row first arrives).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [instance, known, setTabState])

  const back = (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      onClick={onClose}
      // Hidden by the section while the list is beside the detail.
      data-detail-back=""
      className="-ms-2 max-md:h-10"
    >
      <ArrowLeft aria-hidden="true" className="rtl:rotate-180" />
      {t("detail.back")}
    </Button>
  )

  if (!item) {
    return (
      <HarnessScroller className="h-full">
        <div className={HARNESS_DETAIL_CLASS}>
          {back}
          {shown?.phase === "error" && shown.failure ? (
            <FailureNote>
              <p>{t("detail.loadFailed")}</p>
              <p className="text-muted-foreground">{shown.failure.message}</p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="mt-2 max-md:h-10"
                onClick={() => void reloadExtensionDetail(slots, instance)}
              >
                <RotateCw aria-hidden="true" />
                {t("section.retry")}
              </Button>
            </FailureNote>
          ) : (
            <DetailSkeleton />
          )}
        </div>
      </HarnessScroller>
    )
  }

  const title = text(item.title) || instance
  const channel = item.source.official
    ? t("source.official")
    : labels.channel(item.source)
  const showTab = (next: ExtensionDetailTab) =>
    setTabState({ instance, tab: next })
  const settingsCount =
    fields.length + (item.autoAnswerPermissions != null ? 1 : 0)
  const logsAlert =
    item.status.kind === "errored" || item.runtime.kind === "errored"

  const body = (value: ExtensionDetailTab): ReactNode => {
    switch (value) {
      case "about":
        return (
          <Card>
            {detail?.readme ? (
              <SkillMarkdownBody markdown={detail.readme} />
            ) : detail ? (
              <p className="text-sm text-muted-foreground">
                {t("detail.noReadme")}
              </p>
            ) : (
              <DetailSkeleton />
            )}
          </Card>
        )
      case "settings":
        return (
          <Card>
            <ExtensionSettingsPanel
              // Turning it on or off, or updating it, writes the record: the
              // form reads it again rather than save against the one it read.
              // A development link's version is its folder's: its record is
              // the link, renewed when it is linked again.
              key={`${instance}:${item.enabled}:${item.dev ? `link-${item.dev.generation}` : item.version}`}
              item={item}
            />
          </Card>
        )
      case "grants":
        return (
          <div className="min-w-0 space-y-4">
            <Card
              title={t("detail.grants")}
              aside={
                <span className="text-xs text-muted-foreground">
                  {t("detail.grantsHint")}
                </span>
              }
            >
              <div className="min-w-0 space-y-4">
                <HighImpactMarks abilities={item.highImpact} />
                {detail ? (
                  <GrantList grants={detail.grants} />
                ) : (
                  <DetailSkeleton />
                )}
              </div>
            </Card>
            <Card
              title={t("detail.contrib.title")}
              aside={
                <span className="text-xs text-muted-foreground">
                  {t("detail.contrib.hint")}
                </span>
              }
            >
              {detail ? (
                <ContributionList
                  contributes={detail.manifest.contributes ?? {}}
                />
              ) : (
                <DetailSkeleton />
              )}
            </Card>
          </div>
        )
      case "logs":
        return <ExtensionLogsPanel key={instance} instance={instance} />
    }
  }

  return (
    <HarnessScroller className="h-full">
      <article
        aria-labelledby="extension-detail-title"
        className={cn(HARNESS_DETAIL_CLASS, "@container/detail space-y-4")}
      >
        {back}
        <header className="flex min-w-0 items-start gap-4">
          <span className={HARNESS_DETAIL_TILE_CLASS}>
            <ExtensionTile
              icon={item.icon}
              instance={item.instance}
              className="size-5"
            />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <h2
                id="extension-detail-title"
                className={HARNESS_DETAIL_TITLE_CLASS}
              >
                {title}
              </h2>
              <ReviewMark item={item} />
            </div>
            <p className="mt-1 flex min-w-0 flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
              <MachineText>{id}</MachineText>
              <span aria-hidden="true">·</span>
              <span className="tabular-nums">
                {t("row.version", { version: item.version })}
              </span>
              <span aria-hidden="true">·</span>
              <span>{channel}</span>
            </p>
            {item.description && (
              <p className="mt-2 text-sm leading-relaxed text-foreground/80">
                {text(item.description)}
              </p>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <HeaderActions item={item} />
          </div>
        </header>

        <StatusStrip item={item} detail={detail} tab={tab} onTab={showTab} />

        <Tabs
          value={tab}
          onValueChange={(value) => showTab(value as ExtensionDetailTab)}
          className="min-w-0 gap-4"
        >
          <div className="border-b border-border/60">
            <TabsList
              variant="line"
              aria-label={title}
              className="-mb-px flex h-auto max-w-full justify-start gap-5 overflow-x-auto p-0 pb-px [scrollbar-width:none] group-data-horizontal/tabs:h-auto"
            >
              {tabs.map((value) => (
                <TabsTrigger
                  key={value}
                  value={value}
                  data-detail-tab={value}
                  className="h-auto flex-none rounded-none px-0 pt-1 pb-2.5 text-sm group-data-horizontal/tabs:after:-bottom-px"
                >
                  {t(`tabs.${value}`)}
                  {value === "settings" && settingsCount > 0 && (
                    <span
                      className={cn(
                        "inline-flex h-[1.125rem] min-w-[1.125rem] items-center justify-center rounded-full px-1 text-2xs tabular-nums",
                        waitsForSettings
                          ? "bg-tone-warning/15 text-tone-warning"
                          : "bg-muted text-muted-foreground"
                      )}
                    >
                      {settingsCount}
                    </span>
                  )}
                  {value === "logs" && logsAlert && (
                    <span
                      aria-hidden="true"
                      className="size-1.5 rounded-full bg-tone-danger"
                    />
                  )}
                </TabsTrigger>
              ))}
            </TabsList>
          </div>
          <div className="grid min-w-0 grid-cols-1 items-start gap-4 @3xl/detail:grid-cols-[minmax(0,1fr)_17.5rem]">
            <div className="min-w-0">
              {tabs.map((value) => (
                <TabsContent key={value} value={value} className="min-w-0">
                  {value === tab ? body(value) : null}
                </TabsContent>
              ))}
            </div>
            <aside
              aria-label={t("detail.info")}
              className="min-w-0 space-y-4 @3xl/detail:sticky @3xl/detail:top-4"
            >
              <VersionCard item={item} detail={detail} check={check} />
              <SourceCard item={item} detail={detail} />
            </aside>
          </div>
        </Tabs>
      </article>
    </HarnessScroller>
  )
}
