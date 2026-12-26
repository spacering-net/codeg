"use client"

import { Loader2, Plus } from "lucide-react"
import { useTranslations } from "next-intl"

import { SourceIcon } from "@/components/agents/source-picker"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"

import { SourceList, SourceListRow } from "./source-list"
import type { AgentSourcesParts } from "./sources-parts"

/** The default layout of `AgentSources`. */
export function renderAgentSourcesLayout(parts: AgentSourcesParts) {
  return <AgentSourcesDesktopLayout parts={parts} />
}

export function AgentSourcesDesktopLayout({
  parts,
}: {
  parts: AgentSourcesParts
}) {
  return (
    <>
      <SourcesOverview parts={parts} />
      {parts.dialogs}
    </>
  )
}

/**
 * The whole section: the sources, what they lead to and the questions; or,
 * without any source, what to begin with. The open source's details are
 * under its row, or somewhere else (`detailElsewhere`).
 */
export function SourcesOverview({
  parts,
  detailElsewhere = false,
}: {
  parts: AgentSourcesParts
  detailElsewhere?: boolean
}) {
  const t = useTranslations("SourceSettings")
  const { agent, current, error, items, loading, notice } = parts
  if (current && items.length === 0) {
    return (
      <div className="space-y-3">
        {notice}
        {error ? <SettingsError>{error}</SettingsError> : null}
        <section className="space-y-4 rounded-xl border bg-card p-4">
          <div className="space-y-1">
            <h2 className="text-sm font-semibold">
              {t("empty.title", { agent })}
            </h2>
            <p className="text-xs leading-5 text-muted-foreground">
              {current.removed?.length ? t("empty.hintKept") : t("empty.hint")}
            </p>
          </div>
          {parts.start}
        </section>
      </div>
    )
  }
  return (
    <div className="space-y-3">
      {notice}
      <SettingsSection
        icon={SourceIcon}
        title={t("title")}
        description={t("description", { agent })}
        control={
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={!current}
            onClick={parts.add}
          >
            <Plus aria-hidden />
            {t("addButton")}
          </Button>
        }
      >
        {error ? <SettingsError>{error}</SettingsError> : null}
        {loading ? <SourcesLoading /> : null}
        {current ? (
          <>
            <SourceList
              parts={parts}
              details={detailElsewhere ? "elsewhere" : "inline"}
            />
            {parts.rules}
          </>
        ) : null}
      </SettingsSection>
    </div>
  )
}

/** The open source by itself: its row, then its details. */
export function SourcePage({ parts }: { parts: AgentSourcesParts }) {
  const { selected } = parts
  if (!selected) {
    return (
      <div className="p-4">
        {parts.error ? <SettingsError>{parts.error}</SettingsError> : null}
        {parts.loading ? <SourcesLoading /> : null}
      </div>
    )
  }
  return (
    <>
      <div className="relative border-b">
        <SourceListRow item={selected} parts={parts} details={null} />
      </div>
      {parts.detail}
    </>
  )
}

function SourcesLoading() {
  const t = useTranslations("SourceSettings")
  return (
    <p
      role="status"
      className="flex items-center gap-2 text-xs text-muted-foreground"
    >
      <Loader2 className="size-3.5 animate-spin" aria-hidden />
      {t("loading")}
    </p>
  )
}
