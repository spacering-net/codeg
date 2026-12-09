"use client"

/**
 * An extension's detail pane (prototype ①): source card, integrity check,
 * consented grants with high-impact marks, contributions, settings summary,
 * data size, and the actions. Reads `extensions_get`. Export name and props
 * are final.
 */

import { useEffect, useState, type ReactNode } from "react"
import dynamic from "next/dynamic"
import { ArrowLeft, MoreHorizontal, RotateCw, X } from "lucide-react"
import { useFormatter, useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Skeleton } from "@/components/ui/skeleton"
import { Switch } from "@/components/ui/switch"
import { HarnessScroller } from "@/components/harness/harness-scroller"
import {
  HARNESS_CARD_CLASS,
  HARNESS_DETAIL_CLASS,
  HARNESS_DETAIL_HEADER_CLASS,
  HARNESS_DETAIL_TILE_CLASS,
  HARNESS_DETAIL_TITLE_CLASS,
} from "@/components/harness/harness-styles"
import { MachineText } from "@/components/harness/machine-text"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { toErrorMessage } from "@/lib/app-error"
import { getOpenUrlOrigins, setOpenUrlOrigin } from "@/lib/extensions/api"
import { themeContributionTokens } from "@/lib/extensions/declarative-contributions"
import { extensionIdOf, isDevInstance } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  Contributes,
  ExtensionDetail,
  ExtensionListItem,
  InstanceId,
  IntegrityView,
  PanelPlacement,
  UpdateCheck,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import { rowActionOf, useExtensionActions } from "./extension-actions"
import {
  ExtensionTile,
  GrantList,
  HighImpactMarks,
  shortHash,
  useExtensionLabels,
} from "./extension-parts"
import { RowActionButton, STATUS_TONE_CLASS, statusTone } from "./extension-row"
import {
  EXTENSION_DETAIL,
  EXTENSION_UPDATE_CHECKS,
  EXTENSIONS_LIST,
  reloadExtensionDetail,
} from "./extensions-state"

export interface ExtensionDetailPaneProps {
  instance: InstanceId
  /** Back to the list (narrow layouts). */
  onClose: () => void
}

function Card({
  title,
  aside,
  children,
}: {
  title: string
  aside?: ReactNode
  children: ReactNode
}) {
  return (
    <section className={cn(HARNESS_CARD_CLASS, "space-y-3 p-4")}>
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
        <h3 className="text-sm font-semibold">{title}</h3>
        {aside && (
          <span className="text-xs text-muted-foreground">{aside}</span>
        )}
      </div>
      {children}
    </section>
  )
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid min-w-0 grid-cols-[6rem_minmax(0,1fr)] gap-x-3 gap-y-1 text-sm max-md:grid-cols-1">
      <span className="text-xs leading-5 text-muted-foreground">{label}</span>
      <div className="min-w-0 space-y-1">{children}</div>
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

/** A README longer than this starts folded, so the cards under it stay in
 *  reach. */
const README_FOLD_LINES = 24
const README_FOLD_CHARS = 2000

/** The package's README: Markdown with no raw HTML, its links opened in the
 *  browser, its images shown as their text (`SkillMarkdownBody`). */
function ReadmeBody({ markdown }: { markdown: string }) {
  const t = useTranslations("extensions.U1")
  const long =
    markdown.split("\n").length > README_FOLD_LINES ||
    markdown.length > README_FOLD_CHARS
  const [open, setOpen] = useState(false)
  const folded = long && !open
  return (
    <div className="min-w-0 space-y-2">
      <div
        data-folded={folded ? "" : undefined}
        className={cn(
          "relative min-w-0",
          folded &&
            "max-h-80 overflow-hidden after:pointer-events-none after:absolute after:inset-x-0 after:bottom-0 after:h-16 after:bg-gradient-to-t after:from-card after:to-transparent"
        )}
      >
        <SkillMarkdownBody markdown={markdown} />
      </div>
      {long && (
        <Button
          type="button"
          variant="ghost"
          size="xs"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
        >
          {open ? t("detail.readmeLess") : t("detail.readmeMore")}
        </Button>
      )}
    </div>
  )
}

/** The words for an update check's result. */
function useUpdateCheckText() {
  const t = useTranslations("extensions.U1")
  return (check: UpdateCheck): string => {
    switch (check.kind) {
      case "upToDate":
        return t("detail.updates.upToDate")
      case "available":
        return check.version
          ? t("detail.updates.availableVersion", { version: check.version })
          : t("detail.updates.available")
      case "pinned":
        return t("detail.updates.pinned")
      case "notChecked":
        return t("detail.updates.notChecked")
      default:
        return t("detail.updates.unknown")
    }
  }
}

function IntegrityLine({
  integrity,
  detail,
  item,
}: {
  integrity: IntegrityView
  detail: ExtensionDetail
  item: ExtensionListItem
}) {
  const t = useTranslations("extensions.U1")
  const actions = useExtensionActions()
  switch (integrity.kind) {
    case "intact":
      return (
        <p className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <span className="text-tone-success">
            {t("detail.integrity.intact")}
          </span>
          {detail.contentSha256 && (
            <span
              className="font-mono text-xs text-muted-foreground"
              title={detail.contentSha256}
            >
              {t("detail.integrity.treeHash", {
                hash: shortHash(detail.contentSha256),
              })}
            </span>
          )}
        </p>
      )
    case "tampered":
      return (
        <div className="space-y-1.5">
          <p className="font-medium text-tone-danger">
            {t("detail.integrity.tampered")}
          </p>
          <p className="text-xs text-muted-foreground">{integrity.message}</p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="max-md:h-10"
            onClick={() => void actions.reinstall(item)}
          >
            {t("rowActions.reinstall")}
          </Button>
        </div>
      )
    case "notChecked":
      return (
        <p className="text-muted-foreground">
          {t("detail.integrity.notChecked")}
        </p>
      )
    default:
      return null
  }
}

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
    <Row label={t("detail.allowedSites.label")}>
      <p className="text-xs text-muted-foreground">
        {t("detail.allowedSites.hint")}
      </p>
      <ul aria-label={t("detail.allowedSites.label")} className="space-y-1">
        {origins.map((origin) => (
          <li key={origin} className="flex min-w-0 items-center gap-2">
            <MachineText>{origin}</MachineText>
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
    </Row>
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
  const format = useFormatter()
  const text = useExtensionText()
  const labels = useExtensionLabels()
  const updateText = useUpdateCheckText()
  const actions = useExtensionActions()
  const { slots } = useHarnessView()
  const [detailState] = useHarnessSlot(EXTENSION_DETAIL)
  const [list] = useHarnessSlot(EXTENSIONS_LIST)
  const [checks] = useHarnessSlot(EXTENSION_UPDATE_CHECKS)

  useEffect(() => {
    void reloadExtensionDetail(slots, instance)
  }, [slots, instance])

  const shown = detailState.instance === instance ? detailState : null
  const detail = shown?.value ?? null
  // The row is the fresher of the two: the list is read after every action
  // and on every change event.
  const item =
    list.value?.find((entry) => entry.instance === instance) ??
    detail?.item ??
    null
  const dev = isDevInstance(instance)
  const id = extensionIdOf(instance)
  const check = checks[id] ?? null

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
  const tone = statusTone(item.status)
  const statusText = labels.status(item.status, item)
  const review = labels.review(item.source, item.approved)
  const action = rowActionOf(item)
  const showBanner =
    item.status.kind !== "active" || item.dev?.consentRequired === true
  const canToggle =
    !dev &&
    item.status.kind !== "pendingCleanup" &&
    item.status.kind !== "switching" &&
    item.status.kind !== "stopping"
  // The settled result is the list row's: the backend drops a check of an
  // install since updated or moved to another source (E2E-A F1), and the
  // list is read again after every "Check now". The check's own state only
  // says that it is running or why it failed.
  const checkedAt = item.updateCheckedAtMs
  const latestCheck = item.update ?? null
  const fields = detail?.manifest.contributes?.settings?.fields ?? []
  const secrets = fields.filter((field) => field.secret === true).length
  // Nothing to set (a theme, say): no Settings button and no empty dialog.
  // Until the detail is in, the fields are not known; when it could not be
  // read, the button stays (the dialog reads the settings on its own).
  const hasSettings =
    item.autoAnswerPermissions != null ||
    fields.length > 0 ||
    item.status.kind === "settingsNeedRepair" ||
    shown?.phase === "error"

  return (
    <HarnessScroller className="h-full">
      <article
        aria-labelledby="extension-detail-title"
        className={HARNESS_DETAIL_CLASS}
      >
        {back}
        <header className={HARNESS_DETAIL_HEADER_CLASS}>
          <div className="flex min-w-0 items-start gap-3">
            <span className={HARNESS_DETAIL_TILE_CLASS}>
              <ExtensionTile
                icon={item.icon}
                instance={item.instance}
                className="size-5"
              />
            </span>
            <div className="min-w-0 flex-1 space-y-1">
              <h2
                id="extension-detail-title"
                className={HARNESS_DETAIL_TITLE_CLASS}
              >
                {title}
              </h2>
              <p className="text-xs text-muted-foreground">
                <MachineText>{id}</MachineText>
                {" · "}
                {t("row.version", { version: item.version })}
                {item.runtimeMode ? ` · ${labels.mode(item.runtimeMode)}` : ""}
              </p>
              <p className={cn("text-xs", STATUS_TONE_CLASS[tone])}>
                {statusText}
              </p>
            </div>
          </div>
          {item.description && (
            <p className="text-sm text-muted-foreground">
              {text(item.description)}
            </p>
          )}
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {canToggle && (
              <label className="me-2 inline-flex items-center gap-2 text-sm">
                <Switch
                  checked={item.enabled}
                  aria-label={t("actions.enabled")}
                  onCheckedChange={(next) =>
                    void actions.setEnabled(item, next)
                  }
                />
                {item.enabled ? t("actions.enabled") : t("actions.disabled")}
              </label>
            )}
            {hasSettings && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="max-md:h-10"
                onClick={() => actions.settings(item)}
              >
                {t("actions.settings")}
              </Button>
            )}
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="max-md:h-10"
              onClick={() => actions.logs(instance)}
            >
              {t("actions.logs")}
            </Button>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="max-md:h-10"
                  aria-label={t("actions.more")}
                >
                  <MoreHorizontal aria-hidden="true" />
                  {t("actions.more")}
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem
                  onSelect={() => void actions.restart(instance)}
                >
                  {t("actions.restart")}
                </DropdownMenuItem>
                {dev ? (
                  <>
                    {item.dev?.consentRequired && (
                      <DropdownMenuItem
                        onSelect={() => actions.confirmDev(item)}
                      >
                        {t("rowActions.confirmDev")}
                      </DropdownMenuItem>
                    )}
                    <DropdownMenuSeparator />
                    <DropdownMenuItem
                      variant="destructive"
                      onSelect={() => void actions.unlink(item)}
                    >
                      {t("actions.unlink")}
                    </DropdownMenuItem>
                  </>
                ) : (
                  <>
                    <DropdownMenuItem
                      onSelect={() => void actions.checkUpdates(item)}
                    >
                      {t("actions.checkUpdates")}
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onSelect={() => void actions.update(item)}
                    >
                      {t("actions.update")}
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onSelect={() => actions.replaceSource(item)}
                    >
                      {t("actions.replaceSource")}
                    </DropdownMenuItem>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem
                      variant="destructive"
                      onSelect={() => actions.uninstall(item)}
                    >
                      {t("actions.uninstall")}
                    </DropdownMenuItem>
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </header>

        {showBanner && (
          <div
            role="status"
            className={cn(
              "flex min-w-0 flex-wrap items-center gap-2 rounded-lg px-3 py-2 text-sm",
              tone === "danger"
                ? "bg-tone-danger/10"
                : tone === "warning"
                  ? "bg-tone-warning/10"
                  : "bg-muted/60"
            )}
          >
            <span className={cn("min-w-0 flex-1", STATUS_TONE_CLASS[tone])}>
              {item.dev?.consentRequired
                ? t("dev.consentRequired")
                : statusText}
            </span>
            {action && <RowActionButton item={item} action={action} />}
            {item.status.kind === "errored" && (
              <Button
                type="button"
                variant="outline"
                size="xs"
                className="max-md:h-9"
                onClick={() => actions.logs(instance)}
              >
                {t("actions.logs")}
              </Button>
            )}
          </div>
        )}

        {detail?.readme && (
          <Card title={t("detail.about")}>
            <ReadmeBody markdown={detail.readme} />
          </Card>
        )}

        <Card title={t("detail.source")}>
          <Row label={t("detail.from")}>
            <p>{labels.channel(item.source)}</p>
          </Row>
          {review && (
            <Row label={t("detail.review")}>
              <p>{review}</p>
            </Row>
          )}
          <Row label={t("detail.location")}>
            {detail?.srn ? (
              <p>
                {t("detail.srnItem", {
                  ref: detail.srn.itemRef,
                  revision: detail.srn.revision,
                })}
              </p>
            ) : item.dev ? (
              <p>
                <MachineText breaks="path">{item.dev.path}</MachineText>
              </p>
            ) : (
              <p>
                <MachineText>{item.source.spec}</MachineText>
                {item.source.resolved && (
                  <>
                    {" → "}
                    <MachineText>{item.source.resolved}</MachineText>
                  </>
                )}
              </p>
            )}
          </Row>
          {detail && (
            <Row label={t("detail.integrity.label")}>
              <IntegrityLine
                integrity={detail.integrity}
                detail={detail}
                item={item}
              />
            </Row>
          )}
          {!dev && (
            <Row label={t("detail.updates.label")}>
              <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                <span role="status">
                  {check?.phase === "checking"
                    ? t("detail.updates.checking")
                    : check?.phase === "error"
                      ? t("detail.updates.failed", {
                          message: check.message ?? "",
                        })
                      : latestCheck
                        ? updateText(latestCheck)
                        : t("detail.updates.never")}
                </span>
                {checkedAt != null && check?.phase !== "checking" && (
                  <span className="text-xs text-muted-foreground">
                    {t("detail.updates.checkedAt", {
                      time: format.relativeTime(
                        new Date(checkedAt),
                        new Date()
                      ),
                    })}
                  </span>
                )}
                <Button
                  type="button"
                  variant="link"
                  size="xs"
                  className="h-auto px-0"
                  disabled={check?.phase === "checking"}
                  onClick={() => void actions.checkUpdates(item)}
                >
                  {t("detail.updates.checkNow")}
                </Button>
                {latestCheck?.kind === "available" && (
                  <Button
                    type="button"
                    variant="outline"
                    size="xs"
                    className="max-md:h-9"
                    onClick={() => void actions.update(item)}
                  >
                    {t("actions.update")}
                  </Button>
                )}
              </p>
            </Row>
          )}
        </Card>

        <Card title={t("detail.grants")} aside={t("detail.grantsHint")}>
          <HighImpactMarks abilities={item.highImpact} />
          {detail ? <GrantList grants={detail.grants} /> : <DetailSkeleton />}
        </Card>

        <Card title={t("detail.contrib.title")}>
          {detail ? (
            <ContributionList contributes={detail.manifest.contributes ?? {}} />
          ) : (
            <DetailSkeleton />
          )}
        </Card>

        {detail && (
          <Card title={t("detail.more")}>
            <Row label={t("detail.settingsLabel")}>
              <p>
                {fields.length > 0
                  ? t("detail.settingsSummary", {
                      count: fields.length,
                      secrets,
                    })
                  : t("detail.noSettings")}
              </p>
            </Row>
            {detail.dataBytes != null && (
              <Row label={t("detail.data")}>
                <p className="tabular-nums">{labels.bytes(detail.dataBytes)}</p>
              </Row>
            )}
            <AllowedSites instance={instance} />
            {detail.installedAtMs != null && (
              <Row label={t("detail.installedAt")}>
                <p>
                  {format.dateTime(new Date(detail.installedAtMs), {
                    dateStyle: "medium",
                    timeStyle: "short",
                  })}
                </p>
              </Row>
            )}
          </Card>
        )}
      </article>
    </HarnessScroller>
  )
}
