"use client"

import {
  useEffect,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from "react"
import {
  ArrowLeftRight,
  ChartNoAxesColumn,
  ChevronRight,
  DraftingCompass,
  FolderGit2,
  FolderOpenDot,
  Gauge,
  LayoutTemplate,
  Map as MapIcon,
  Monitor,
  Puzzle,
  QrCode,
  Rocket,
  SquareTerminal,
  Zap,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import {
  ExtensionNavBadge,
  useExtensionNavRows,
  useOpenExtensionPage,
} from "@/components/extensions/nav-rows"
import { StatusBarExtensions } from "@/components/extensions/status-bar-items"
import { HarnessUpdatesBadge } from "@/components/harness/harness-updates-badge"
import { CommandDropdown } from "@/components/layout/command-dropdown"
import {
  QuickActionsDialogs,
  useQuickActions,
} from "@/components/layout/quick-actions-menu"
import { StatusBarAlerts } from "@/components/layout/status-bar-alerts"
import { StatusBarMcp } from "@/components/layout/status-bar-mcp"
import { StatusBarRemoteAccess } from "@/components/layout/status-bar-remote-access"
import { StatusBarStats } from "@/components/layout/status-bar-stats"
import { StatusBarTasks } from "@/components/layout/status-bar-tasks"
import { StatusBarUpdate } from "@/components/layout/status-bar-update"
import {
  phoneSettingsGroup,
  type PhoneSettingsEntry,
  type PhoneSettingsGroup,
  type PhoneSettingsSectionId,
} from "@/components/settings/settings-catalog"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { ScrollArea } from "@/components/ui/scroll-area"
import { useHarnessView } from "@/contexts/harness-view-context"
import { useAutomationsView } from "@/contexts/automations-view-context"
import { openNativeSwitcher, useNativeShellInfo } from "@/lib/native-shell"
import { isNativeShell } from "@/lib/transport/detect"
import { cn } from "@/lib/utils"

import { useMobileLayout } from "../mobile-layout"
import type { MobilePageRoute } from "../mobile-location"
import {
  useMobileLocationSelect,
  useMobileNavActions,
} from "../mobile-navigator"
import { MobileTabHeader } from "../mobile-tab-header"
import { useMobileTerminalActions } from "../mobile-terminal-drawer"
import { MobileSrnAccountCard } from "./mobile-srn-account-card"

const noSubscribe = () => () => {}

/** A card's row of status-bar items. */
const STATUS_ROW =
  "flex min-h-11 flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3 text-xs text-muted-foreground"

/** A settings card. */
const CARD = "overflow-hidden rounded-xl border border-border/60 bg-card"

/** A titled group: its rows in one card, or — `plain` — its own cards. */
function Section({
  title,
  plain = false,
  children,
}: {
  title: string
  plain?: boolean
  children: ReactNode
}) {
  return (
    <section className="px-4 pt-5">
      <h2 className="px-1 pb-1.5 text-xs font-medium text-muted-foreground">
        {title}
      </h2>
      {plain ? children : <div className={CARD}>{children}</div>}
    </section>
  )
}

function Row({
  icon: Icon,
  iconNode,
  label,
  hint,
  trailing,
  onClick,
  disabled = false,
  selected = false,
}: {
  icon?: ComponentType<{ className?: string }>
  iconNode?: ReactNode
  label: ReactNode
  hint?: ReactNode
  trailing?: ReactNode
  onClick?: () => void
  disabled?: boolean
  /** Its page is open beside the list (a wide screen). */
  selected?: boolean
}) {
  const body = (
    <>
      <span className="flex size-5 shrink-0 items-center justify-center text-muted-foreground">
        {iconNode ?? (Icon ? <Icon className="size-5" /> : null)}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm">{label}</span>
        {hint ? (
          <span className="block truncate text-xs text-muted-foreground">
            {hint}
          </span>
        ) : null}
      </span>
      {trailing}
      {onClick ? (
        <ChevronRight
          aria-hidden
          className="size-4 shrink-0 text-muted-foreground rtl:rotate-180"
        />
      ) : null}
    </>
  )
  const className = cn(
    "flex min-h-12 w-full items-center gap-3 border-b border-border/50 px-4 py-2.5 text-start last:border-b-0",
    disabled && "opacity-60"
  )
  return onClick ? (
    <button
      type="button"
      onClick={onClick}
      aria-current={selected ? "page" : undefined}
      className={cn(
        className,
        selected ? "bg-muted" : "hover:bg-muted/60 active:bg-muted/60"
      )}
    >
      {body}
    </button>
  ) : (
    <div className={className}>{body}</div>
  )
}

/** The page open beside the list (a wide screen), to mark its row: its
 *  route and its extension, each read on its own (a primitive), so the tab
 *  kept behind another renders again only when they change. */
function useShownPage(): { route: MobilePageRoute; ext: string | null } | null {
  const compact = useMobileLayout() === "compact"
  const route = useMobileLocationSelect(({ view }) =>
    !compact && view?.v === "page" ? view.route : null
  )
  const ext = useMobileLocationSelect(({ view }) =>
    !compact && view?.v === "page" ? view.ext : null
  )
  return route === null ? null : { route, ext }
}

/** The Settings page open beside the list (a wide screen), to mark its
 *  row — a primitive, as `useShownPage`'s. */
function useShownSettings(): PhoneSettingsSectionId | null {
  const compact = useMobileLayout() === "compact"
  return useMobileLocationSelect(({ view }) =>
    !compact && view?.v === "settings" ? view.section : null
  )
}

/** A group of Settings pages, from the one list of them
 *  (`settings-catalog`), titled by its id under `Mobile.me`: each row
 *  pushes its page. */
function SettingsGroup({
  group,
  entries,
  shown,
  onOpen,
}: {
  group: PhoneSettingsGroup
  entries: readonly PhoneSettingsEntry[]
  shown: PhoneSettingsSectionId | null
  onOpen: (section: PhoneSettingsSectionId) => void
}) {
  const tMe = useTranslations("Mobile.me")
  const tSettings = useTranslations("SettingsShell")
  if (entries.length === 0) return null
  return (
    <Section title={tMe(group)}>
      {entries.map((entry) => (
        <Row
          key={entry.id}
          icon={entry.icon}
          label={tSettings(`nav.${entry.labelKey}` as const)}
          onClick={() => onOpen(entry.id)}
          selected={shown === entry.id}
        />
      ))}
    </Section>
  )
}

function Tag({ children }: { children: ReactNode }) {
  return (
    <span className="shrink-0 rounded-4xl bg-muted px-2 py-0.5 text-2xs text-muted-foreground">
      {children}
    </span>
  )
}

function ExtensionRows() {
  const rows = useExtensionNavRows()
  if (rows.length === 0) return null
  return <ExtensionSection rows={rows} />
}

// The page opener needs the workspace shell: only once there are rows.
function ExtensionSection({
  rows,
}: {
  rows: ReturnType<typeof useExtensionNavRows>
}) {
  const t = useTranslations("Mobile.me")
  const open = useOpenExtensionPage()
  const shownPage = useShownPage()
  return (
    <Section title={t("extensions")}>
      {rows.map((row) => (
        <Row
          key={row.key}
          iconNode={
            <ExtensionIcon
              icon={row.icon}
              extension={row.extension}
              fallback={Puzzle}
              className="size-5"
            />
          }
          label={row.title}
          hint={row.hint}
          trailing={
            row.badge ? (
              <ExtensionNavBadge
                count={row.badge.count}
                tone={row.badge.tone}
              />
            ) : null
          }
          onClick={() => open(row.key)}
          selected={
            shownPage?.route === "extension" && shownPage.ext === row.key
          }
        />
      ))}
    </Section>
  )
}

/**
 * The Settings tab (id `settings`; "me", then the navigation, before): this
 * computer's SRN account, the computer (and the others the app reaches),
 * the agents and models, the workbench's pages, the extensions' pages, how
 * the services are, the project actions, the preferences and the system.
 * Everything here opens what the desktop has — its pages and every Settings
 * page but the keyboard shortcuts pushed as screens, its status items and
 * their popovers, its dialogs.
 */
export function MobileSettingsScreen() {
  const t = useTranslations("Mobile")
  const tMe = useTranslations("Mobile.me")
  const tSidebar = useTranslations("Folder.sidebar")
  const tFolder = useTranslations("Folder.folderNameDropdown")
  const tTokens = useTranslations("TokenUsage")
  const tLimits = useTranslations("UsageLimits")
  const { push } = useMobileNavActions()
  const { liveCount: terminalLiveCount, openTerminal } =
    useMobileTerminalActions()
  const quick = useQuickActions()
  const { updatesCount: harnessUpdates } = useHarnessView()
  const { unseenFailures } = useAutomationsView()
  // Kept, hidden, behind another tab or a pushed screen: the menus and
  // popovers below portal to the page's body, where hiding this tab does not
  // reach — so they go while it is hidden (the status items are mounted
  // again, closed, when it is back), and its dialogs close. The account's
  // card stays, and hides its own: mounted again, it would load again.
  const hidden = useOverlayHostHidden()
  const { setFolderDialogOpen, setCloneOpen } = quick
  useEffect(() => {
    if (!hidden) return
    setFolderDialogOpen(false)
    setCloneOpen(false)
  }, [hidden, setFolderDialogOpen, setCloneOpen])
  const address = useSyncExternalStore(
    noSubscribe,
    () => window.location.host,
    () => ""
  )
  // In the mobile app the page's address is the phone's own loopback: the
  // app names the computer, and switches to another one.
  const [native] = useState(isNativeShell)
  const nativeInfo = useNativeShellInfo()
  const host = native ? (nativeInfo?.host.name ?? "") : address

  const page = (route: MobilePageRoute) => () =>
    push({ v: "page", route, ext: null })
  const shownPage = useShownPage()
  const pageRow = (route: MobilePageRoute) => ({
    onClick: page(route),
    selected: shownPage?.route === route,
  })
  // The groups of Settings pages, read once: which pages this window lists
  // does not change while it is open.
  const [settingsGroups] = useState(() => ({
    agentsModels: phoneSettingsGroup("agentsModels"),
    preferences: phoneSettingsGroup("preferences"),
    system: phoneSettingsGroup("system"),
  }))
  const shownSettings = useShownSettings()
  const openSettings = (section: PhoneSettingsSectionId) =>
    push({ v: "settings", section, sub: null })
  const settingsGroup = (group: PhoneSettingsGroup) => (
    <SettingsGroup
      group={group}
      entries={settingsGroups[group]}
      shown={shownSettings}
      onOpen={openSettings}
    />
  )

  return (
    <>
      <MobileTabHeader title={t("tabs.settings")} />
      <ScrollArea className="min-h-0 flex-1">
        <div className="pb-[var(--mobile-tabbar-inset,1.5rem)]">
          {/* This computer's account — read-only where it cannot be
              managed from here (a relay, the app) — in every mode. */}
          <div className="min-h-[4.375rem] px-4 pt-4">
            <MobileSrnAccountCard />
          </div>

          <Section title={tMe("machine")}>
            <Row
              icon={Monitor}
              label={tMe("thisMachine")}
              hint={host || undefined}
              trailing={<Tag>{tMe("current")}</Tag>}
            />
            {native ? (
              <Row
                icon={ArrowLeftRight}
                label={tMe("switchMachine")}
                hint={tMe("switchMachineHint")}
                onClick={() => void openNativeSwitcher()}
              />
            ) : (
              <Row
                icon={QrCode}
                label={tMe("addMachine")}
                hint={tMe("addMachineHint")}
                trailing={<Tag>{tMe("comingSoon")}</Tag>}
                disabled
              />
            )}
          </Section>

          {settingsGroup("agentsModels")}

          <Section title={tMe("workbench")}>
            <Row
              icon={SquareTerminal}
              label={t("conversation.terminal")}
              trailing={
                terminalLiveCount > 0 ? <Tag>{terminalLiveCount}</Tag> : null
              }
              onClick={() => void openTerminal()}
            />
            <Row
              icon={LayoutTemplate}
              label={tSidebar("forge")}
              {...pageRow("forge")}
            />
            <Row
              icon={Zap}
              label={tSidebar("automations")}
              trailing={
                unseenFailures > 0 ? (
                  <span className="inline-flex h-5 min-w-5 items-center justify-center rounded-4xl bg-destructive/15 px-1.5 text-2xs font-medium text-destructive">
                    {unseenFailures}
                  </span>
                ) : null
              }
              {...pageRow("automations")}
            />
            <Row
              icon={MapIcon}
              label={tSidebar("canvas")}
              {...pageRow("canvas")}
            />
            <Row
              icon={DraftingCompass}
              label={tSidebar("harness")}
              hint={tSidebar("harnessHint")}
              trailing={
                harnessUpdates > 0 ? (
                  <HarnessUpdatesBadge count={harnessUpdates} />
                ) : null
              }
              {...pageRow("harness")}
            />
            <Row
              icon={ChartNoAxesColumn}
              label={tTokens("title")}
              {...pageRow("tokenUsage")}
            />
            <Row
              icon={Gauge}
              label={tLimits("tabLimits")}
              {...pageRow("usageLimits")}
            />
          </Section>

          <ExtensionRows />

          {/* The status bar's own items, each with its popover, in the two
            clusters the desktop's bar keeps at its two ends: the workspace's
            numbers (its other left item, the account, is the card at the
            top), then the services, the updates and the commands to run. */}
          <Section title={tMe("status")} plain>
            <div className="flex flex-col gap-2">
              {/* No numbers to show yet — nothing in it, or `StatusBarStats`'s
                own row with nothing in that: no card. */}
              <div
                className={cn(
                  CARD,
                  STATUS_ROW,
                  "empty:hidden has-[>div:empty]:hidden"
                )}
              >
                {hidden ? null : <StatusBarStats />}
              </div>
              <div className={cn(CARD, STATUS_ROW)}>
                {hidden ? null : (
                  <>
                    <StatusBarExtensions compact />
                    <StatusBarUpdate />
                    <StatusBarTasks />
                    <CommandDropdown />
                    <StatusBarMcp />
                    <StatusBarRemoteAccess />
                    <StatusBarAlerts />
                  </>
                )}
              </div>
            </div>
          </Section>

          <Section title={tMe("projects")}>
            <Row
              icon={FolderOpenDot}
              label={tFolder("openFolder")}
              onClick={() => quick.setFolderDialogOpen(true)}
            />
            <Row
              icon={FolderGit2}
              label={tFolder("cloneRepository")}
              onClick={() => quick.setCloneOpen(true)}
            />
            <Row
              icon={Rocket}
              label={tFolder("projectBoot")}
              onClick={quick.handleProjectBoot}
            />
          </Section>

          {settingsGroup("preferences")}

          {settingsGroup("system")}
        </div>
      </ScrollArea>
      <QuickActionsDialogs actions={quick} />
    </>
  )
}
