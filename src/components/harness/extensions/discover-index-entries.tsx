"use client"

/**
 * The discovery page with an index selected (prototype ⑩): that index's
 * entries (`extensions_index_entries`), each marked with the index's name
 * and "not officially reviewed"; "Install" stages the entry's `latest`
 * source and opens the same consent dialog as every other install.
 *
 * Its own search box (`IndexSearchBox`, in place of the catalog's) filters
 * the entries here: what is typed never goes to the official catalog.
 */

import { useEffect, useState, type Ref } from "react"
import { Loader2, Puzzle, RotateCw, Search, SearchX } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Skeleton } from "@/components/ui/skeleton"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionListItem,
  IndexListingEntry,
  SourceSpec,
} from "@/lib/extensions/types.gen"
import {
  DISCOVER_INDEX_ENTRIES,
  DISCOVER_INDEX_QUERY,
  EXTENSIONS_LIST,
  extMessageOf,
  indexListingName,
  loadIndexEntries,
  openPreviewDialog,
  reloadExtensions,
  stagePreview,
} from "./extensions-state"

const GRID_CLASS =
  "grid grid-cols-1 gap-4 @2xl/discover:grid-cols-2 @5xl/discover:grid-cols-3"

/** The version the entry's latest source installs, when it says. */
function latestVersion(entry: IndexListingEntry): string | null {
  const latest = entry.latest
  if (latest?.kind === "index") return latest.expect.version
  return entry.entry.versions?.[0]?.version ?? null
}

/** The version installed under the entry's id now. From the installed
 *  list, which is read again after every install and uninstall (the
 *  listing is read once per index, so what it said goes stale); only
 *  before that list is first read, from the listing. The installed copy's
 *  instance is the id itself (a development link's is `dev:`-prefixed). */
function installedVersionOf(
  entry: IndexListingEntry,
  installedList: readonly ExtensionListItem[] | null
): string | null {
  if (installedList === null) return entry.installedVersion ?? null
  return (
    installedList.find((item) => item.instance === entry.entry.id)?.version ??
    null
  )
}

function EntryCard({
  entry,
  installed,
  indexName,
  installing,
  onInstall,
}: {
  entry: IndexListingEntry
  /** The version installed under its id, if any. */
  installed: string | null
  indexName: string
  installing: boolean
  onInstall: (spec: SourceSpec) => void
}) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const title = text(entry.entry.title) || entry.entry.id
  const description = text(entry.entry.description)
  const version = latestVersion(entry)
  const latest = entry.latest ?? null
  // Installed at this version: offered again all the same — the preview
  // says whether that is a reinstall or a source replacement.
  const sameVersion =
    installed !== null && version !== null && installed === version
  return (
    <li
      aria-label={title}
      className="flex min-w-0 flex-col gap-3 rounded-xl border bg-card p-4"
    >
      <div className="flex min-w-0 items-start gap-3">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
          <Puzzle aria-hidden="true" className="size-4" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-semibold">{title}</p>
          <p className="truncate text-xs text-muted-foreground">
            {entry.entry.id}
            {version ? ` · ${version}` : ""}
          </p>
        </div>
      </div>
      {description && (
        <p className="line-clamp-3 text-sm text-muted-foreground">
          {description}
        </p>
      )}
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <DiscoverMark size="sm">{t("discover.kind")}</DiscoverMark>
        <DiscoverMark size="sm" tone="info">
          {t("discover.fromIndex", { name: indexName })}
        </DiscoverMark>
        <DiscoverMark size="sm" tone="warning">
          {t("source.notReviewed")}
        </DiscoverMark>
        {installed && (
          <DiscoverMark size="sm" tone="success">
            {t("discover.installed", { version: installed })}
          </DiscoverMark>
        )}
      </div>
      <div className="mt-auto flex justify-end">
        <Button
          type="button"
          size="sm"
          variant={installed ? "outline" : "default"}
          disabled={!latest || installing}
          title={latest ? undefined : t("discover.noVersion")}
          onClick={() => {
            if (latest) onInstall(latest)
          }}
        >
          {installing && (
            <Loader2 aria-hidden="true" className="animate-spin" />
          )}
          {installed
            ? sameVersion
              ? t("rowActions.reinstall")
              : t("discover.update")
            : t("discover.install")}
        </Button>
      </div>
    </li>
  )
}

export function DiscoverIndexEntries({ url }: { url: string }) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const { slots } = useHarnessView()
  const [state] = useHarnessSlot(DISCOVER_INDEX_ENTRIES)
  const [query] = useHarnessSlot(DISCOVER_INDEX_QUERY)
  const [installedList] = useHarnessSlot(EXTENSIONS_LIST)
  const [installing, setInstalling] = useState<string | null>(null)

  useEffect(() => {
    void loadIndexEntries(slots, url)
  }, [slots, url])

  // The installed list is the Extensions section's; Discover may be the
  // first page that needs it.
  useEffect(() => {
    if (installedList.phase === "idle") void reloadExtensions(slots)
  }, [installedList.phase, slots])

  const shown = state.url === url ? state : null
  const listing = shown?.value ?? null

  const install = async (id: string, spec: SourceSpec) => {
    if (installing) return
    setInstalling(id)
    try {
      const result = await stagePreview({ kind: "source", spec })
      if (result.kind === "staged") openPreviewDialog(slots, result.staged)
    } catch (error) {
      toast.error(t("actions.previewFailed"), {
        description: extMessageOf(error),
      })
    } finally {
      setInstalling(null)
    }
  }

  if (!listing) {
    if (shown?.phase === "error" && shown.failure) {
      return (
        <FailureNote>
          <p className="font-medium">{t("discover.loadFailed")}</p>
          <p>{shown.failure.message}</p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="mt-2"
            onClick={() => void loadIndexEntries(slots, url, true)}
          >
            <RotateCw aria-hidden="true" />
            {t("section.retry")}
          </Button>
        </FailureNote>
      )
    }
    return (
      <ul aria-hidden="true" className={GRID_CLASS}>
        {Array.from({ length: 3 }, (_, index) => (
          <li key={index}>
            <Skeleton className="h-40 w-full rounded-xl" />
          </li>
        ))}
      </ul>
    )
  }

  const indexName = indexListingName(listing)
  const needle = query.trim().toLowerCase()
  const entries = needle
    ? listing.entries.filter((entry) =>
        [entry.entry.id, text(entry.entry.title), text(entry.entry.description)]
          .join("\n")
          .toLowerCase()
          .includes(needle)
      )
    : listing.entries

  // A refresh that failed: what was read before stays listed, under this.
  const refreshFailure =
    shown?.phase === "error" && shown.failure ? (
      <FailureNote>
        <p className="font-medium">{t("discover.loadFailed")}</p>
        <p>{shown.failure.message}</p>
      </FailureNote>
    ) : null

  if (entries.length === 0) {
    return (
      <div className="space-y-3">
        {refreshFailure}
        <div className="flex min-h-64 items-center justify-center p-6">
          <div className="flex max-w-md flex-col items-center gap-2 text-center">
            <span className="flex size-10 items-center justify-center rounded-xl bg-muted text-muted-foreground">
              <SearchX aria-hidden="true" className="size-5" />
            </span>
            <p className="text-sm font-medium">
              {needle ? t("discover.noMatch") : t("discover.empty")}
            </p>
          </div>
        </div>
      </div>
    )
  }

  return (
    <div className="space-y-3">
      {refreshFailure}
      <ul
        aria-label={t("discover.entries", { name: indexName })}
        className={GRID_CLASS}
      >
        {entries.map((entry) => (
          <EntryCard
            key={entry.entry.id}
            entry={entry}
            installed={installedVersionOf(entry, installedList.value)}
            indexName={indexName}
            installing={installing === entry.entry.id}
            onInstall={(spec) => void install(entry.entry.id, spec)}
          />
        ))}
      </ul>
    </div>
  )
}

/** The search box while an index is listed (in place of the catalog's). */
export function IndexSearchBox({
  inputRef,
}: {
  inputRef?: Ref<HTMLInputElement>
}) {
  const t = useTranslations("extensions.U1")
  const [query, setQuery] = useHarnessSlot(DISCOVER_INDEX_QUERY)
  return (
    <div className="relative min-w-0">
      <Search
        aria-hidden="true"
        className="pointer-events-none absolute start-3.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
      />
      <input
        ref={inputRef}
        type="text"
        inputMode="search"
        autoComplete="off"
        spellCheck={false}
        value={query}
        aria-label={t("discover.searchLabel")}
        placeholder={t("discover.searchPlaceholder")}
        onChange={(event) => setQuery(event.target.value)}
        className="h-10 w-full min-w-0 rounded-full border border-input bg-background ps-10 pe-4 text-sm shadow-xs outline-none transition-[color,box-shadow,border-color] placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 ws-msg-chip"
      />
    </div>
  )
}
