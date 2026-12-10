"use client"

/**
 * Harness › Extensions (plan §10.4, prototype ①②): installed extensions and
 * development links grouped by channel, each row with its source label,
 * version, status, update hint and actions (enable/disable, settings, logs,
 * restart, check for updates, update, replace source, uninstall); the
 * detail pane; the "Install extension" menu (from a source, load a local
 * folder, extension sources). Registered as the `extensions` section
 * (`HARNESS_SECTION_IDS`, `SECTION_VIEWS`, the refresh switch), shown only
 * while the switch is on. Section views take no props.
 */

import { useEffect, useMemo, type ReactNode } from "react"
import {
  ChevronDown,
  MousePointerClick,
  Plus,
  Puzzle,
  RotateCw,
  Search,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Input } from "@/components/ui/input"
import { Skeleton } from "@/components/ui/skeleton"
import { HarnessScroller } from "@/components/harness/harness-scroller"
import {
  HARNESS_GROUP_LABEL_CLASS,
  HARNESS_LIST_PAD_CLASS,
  HARNESS_LIST_PANE_CLASS,
  HARNESS_ROW_GROUPS_CLASS,
  HARNESS_ROWS_CLASS,
  HARNESS_SEARCH_CLASS,
  HARNESS_TOOLBAR_CLASS,
} from "@/components/harness/harness-styles"
import { EmptyState, FailureNote } from "@/components/harness/skills/skill-bits"
import {
  useConsumeHarnessTarget,
  useHarnessSlot,
  useHarnessView,
} from "@/contexts/harness-view-context"
import { useElementWidth } from "@/hooks/use-element-width"
import { useIsMobile } from "@/hooks/use-mobile"
import { onInstallsChanged } from "@/lib/extensions/api"
import { extensionIdOf } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type { ExtensionListItem, InstanceId } from "@/lib/extensions/types.gen"
import { subscribeSafely } from "@/lib/harness/updates"
import { onTransportReconnect } from "@/lib/platform"
import { cn } from "@/lib/utils"
import { useExtensionsStore } from "@/stores/extensions-store"
import { ExtensionDetailPane } from "./extension-detail"
import { ExtensionDialogs } from "./extension-dialogs"
import { ExtensionRow } from "./extension-row"
import {
  coalesceInstallsChanged,
  EXTENSIONS_LIST,
  EXTENSIONS_QUERY,
  EXTENSIONS_SELECTED,
  EXTENSION_DETAIL_TAB,
  openDevLinkDialog,
  openInstallSourceDialog,
  openSourcesDialog,
  reloadExtensions,
  reloadExtensionsView,
} from "./extensions-state"

/** Below this width the list and the detail take turns. */
const SPLIT_MIN_PX = 720

type Group = "official" | "selfInstalled" | "dev"

const GROUPS: readonly Group[] = ["official", "selfInstalled", "dev"]

function groupOf(item: ExtensionListItem): Group {
  if (item.dev) return "dev"
  return item.channel === "official" ? "official" : "selfInstalled"
}

/** The "Install extension" button and its menu. */
function InstallMenu() {
  const t = useTranslations("extensions.U1")
  const { slots } = useHarnessView()
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button type="button" size="sm" className="shrink-0 max-md:h-10">
          <Plus aria-hidden="true" />
          {t("section.install.button")}
          <ChevronDown aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-64">
        <DropdownMenuItem onSelect={() => openInstallSourceDialog(slots)}>
          <span className="flex flex-col">
            <span>{t("section.install.fromSource")}</span>
            <span className="text-xs text-muted-foreground">
              {t("section.install.fromSourceHint")}
            </span>
          </span>
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => openDevLinkDialog(slots)}>
          {t("section.install.devFolder")}
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => openSourcesDialog(slots)}>
          <span className="flex flex-col">
            <span>{t("section.install.sources")}</span>
            <span className="text-xs text-muted-foreground">
              {t("section.install.sourcesHint")}
            </span>
          </span>
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function ListSkeleton() {
  return (
    <ul aria-hidden="true" className={HARNESS_ROWS_CLASS}>
      {Array.from({ length: 3 }, (_, index) => (
        <li key={index}>
          <Skeleton className="h-16 w-full rounded-xl" />
        </li>
      ))}
    </ul>
  )
}

/** Keeps the list current while the section is on show: once on opening,
 *  once per burst of `extensions://installs-changed`
 *  (`coalesceInstallsChanged`), and after a reconnect (events sent while
 *  the stream was down are lost). */
function useExtensionsSync() {
  const { slots } = useHarnessView()
  useEffect(() => {
    reloadExtensionsView(slots)
    let disposed = false
    let unsubscribe: (() => void) | null = null
    const changed = coalesceInstallsChanged((instance) =>
      reloadExtensionsView(slots, instance)
    )
    void subscribeSafely(() =>
      onInstallsChanged((payload) => {
        changed.cue(payload?.instance ?? null)
      })
    ).then((off) => {
      if (disposed) off?.()
      else unsubscribe = off
    })
    let offReconnect: (() => void) | null = null
    try {
      offReconnect = onTransportReconnect(() => reloadExtensionsView(slots))
    } catch {
      // No transport (a test): nothing to follow.
    }
    return () => {
      disposed = true
      changed.cancel()
      unsubscribe?.()
      offReconnect?.()
    }
  }, [slots])
}

function SectionBody() {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const { slots, discoverEnabled, setSection } = useHarnessView()
  const [list] = useHarnessSlot(EXTENSIONS_LIST)
  const [query, setQuery] = useHarnessSlot(EXTENSIONS_QUERY)
  const [selected, setSelectedSlot] = useHarnessSlot(EXTENSIONS_SELECTED)
  const [, setDetailTab] = useHarnessSlot(EXTENSION_DETAIL_TAB)
  // Opening another extension (or leaving one) forgets the tab shown last:
  // a row opens on its own first tab, Settings while it waits for them. The
  // one already open keeps its tab.
  const setSelected = (instance: InstanceId | null) => {
    if (instance === selected) return
    setDetailTab(null)
    setSelectedSlot(instance)
  }
  const isMobile = useIsMobile()
  const [rootRef, width] = useElementWidth<HTMLDivElement>()
  useExtensionsSync()

  // `openHarness({ section: "extensions", instance })`.
  const target = useConsumeHarnessTarget("extensions", (requested) => {
    setSelected(requested.instance)
  })
  const shownSelected = target ? target.instance : selected

  // Unmeasured (the first render, and jsdom) counts as wide.
  const split = !isMobile && (width === 0 || width >= SPLIT_MIN_PX)

  const items = list.value
  const needle = query.trim().toLowerCase()
  const groups = useMemo(() => {
    const byGroup = new Map<Group, ExtensionListItem[]>()
    for (const item of items ?? []) {
      if (needle) {
        const haystack = [
          text(item.title),
          item.instance,
          extensionIdOf(item.instance),
          item.source.spec,
        ]
          .join("\n")
          .toLowerCase()
        if (!haystack.includes(needle)) continue
      }
      const group = groupOf(item)
      const members = byGroup.get(group) ?? []
      members.push(item)
      byGroup.set(group, members)
    }
    return GROUPS.flatMap((group) => {
      const members = byGroup.get(group)
      return members ? [{ group, members }] : []
    })
  }, [items, needle, text])

  const retry = () => void reloadExtensions(slots)

  let body: ReactNode
  if (!items) {
    body =
      list.phase === "error" && list.failure ? (
        <FailureNote>
          <p>
            {list.failure.kind === "unsupported"
              ? t("section.unsupported")
              : t("section.loadFailed")}
          </p>
          {list.failure.kind !== "unsupported" && (
            <p className="text-muted-foreground">{list.failure.message}</p>
          )}
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="mt-2 max-md:h-10"
            onClick={retry}
          >
            <RotateCw aria-hidden="true" />
            {t("section.retry")}
          </Button>
        </FailureNote>
      ) : (
        <ListSkeleton />
      )
  } else if (items.length === 0) {
    body = (
      <EmptyState
        icon={<Puzzle aria-hidden="true" className="size-5" />}
        title={t("section.empty.title")}
        hint={t("section.empty.hint")}
      >
        {discoverEnabled && (
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="mt-1 max-md:h-10"
            onClick={() => setSection("discover")}
          >
            {t("section.empty.discover")}
          </Button>
        )}
      </EmptyState>
    )
  } else if (groups.length === 0) {
    body = (
      <EmptyState
        icon={<Search aria-hidden="true" className="size-5" />}
        title={t("section.noMatch", { query: query.trim() })}
      />
    )
  } else {
    body = (
      <div className={HARNESS_ROW_GROUPS_CLASS}>
        {list.phase === "error" && list.failure && (
          <FailureNote>
            {t("section.refreshFailed", { message: list.failure.message })}
          </FailureNote>
        )}
        {groups.map(({ group, members }) => (
          <section
            key={group}
            aria-labelledby={`extensions-group-${group}`}
            className="min-w-0"
          >
            <h3
              id={`extensions-group-${group}`}
              className={HARNESS_GROUP_LABEL_CLASS}
            >
              {t(`section.groups.${group}`)}
              <span className="tabular-nums">{members.length}</span>
            </h3>
            <ul
              aria-label={t(`section.groups.${group}`)}
              className={HARNESS_ROWS_CLASS}
            >
              {members.map((item) => (
                <ExtensionRow
                  key={item.instance}
                  item={item}
                  selected={item.instance === shownSelected}
                  onSelect={() => setSelected(item.instance)}
                />
              ))}
            </ul>
          </section>
        ))}
      </div>
    )
  }

  const toolbar = (
    <div className={HARNESS_TOOLBAR_CLASS}>
      <div role="search" className="relative min-w-0 flex-1">
        <Search
          aria-hidden="true"
          className="pointer-events-none absolute start-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
        />
        <Input
          type="text"
          inputMode="search"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          aria-label={t("section.search.label")}
          placeholder={t("section.search.placeholder")}
          className={cn(HARNESS_SEARCH_CLASS, "ps-9")}
        />
      </div>
      <InstallMenu />
    </div>
  )

  const listPane = (
    <HarnessScroller tabIndex={-1} className="flex-1">
      <div className={cn("min-w-0", HARNESS_LIST_PAD_CLASS)}>{body}</div>
    </HarnessScroller>
  )

  const detail =
    shownSelected !== null ? (
      <ExtensionDetailPane
        key={shownSelected}
        instance={shownSelected}
        onClose={() => setSelected(null)}
      />
    ) : null

  return (
    <div
      ref={rootRef}
      className="@container/extensions flex h-full min-h-0 min-w-0 flex-col"
    >
      {split ? (
        <>
          {toolbar}
          <div className="flex min-h-0 min-w-0 flex-1">
            <div className={HARNESS_LIST_PANE_CLASS}>{listPane}</div>
            <div className="min-h-0 min-w-0 flex-1 [&_[data-detail-back]]:hidden">
              {detail ?? (
                <EmptyState
                  icon={
                    <MousePointerClick aria-hidden="true" className="size-5" />
                  }
                  title={t("section.pick")}
                />
              )}
            </div>
          </div>
        </>
      ) : detail ? (
        <div className="min-h-0 min-w-0 flex-1">{detail}</div>
      ) : (
        <>
          {toolbar}
          {listPane}
        </>
      )}
      <ExtensionDialogs />
    </div>
  )
}

export function ExtensionsSection() {
  const enabled = useExtensionsStore((state) => state.enabled)
  if (!enabled) return null
  return <SectionBody />
}
