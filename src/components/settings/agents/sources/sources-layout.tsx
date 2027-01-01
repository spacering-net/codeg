"use client"

import { Loader2, Plus } from "lucide-react"
import { useTranslations } from "next-intl"

import { SettingCard, SettingGroup } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"

import { SigningInRows, SourceList, SourceListRow } from "./source-list"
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
      <>
        {notice}
        {error ? <SettingsError>{error}</SettingsError> : null}
        <SettingGroup
          title={t("empty.title", { agent })}
          description={
            current.removed?.length ? t("empty.hintKept") : t("empty.hint")
          }
        >
          {current.signing_in?.length ? (
            <SettingCard>
              <SigningInRows parts={parts} />
            </SettingCard>
          ) : null}
          {parts.start}
        </SettingGroup>
      </>
    )
  }
  return (
    <>
      {notice}
      <SettingGroup
        description={t("description", { agent })}
        control={
          <Button
            type="button"
            size="xs"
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
          <SourceList
            parts={parts}
            details={detailElsewhere ? "elsewhere" : "inline"}
          />
        ) : null}
      </SettingGroup>
      {current ? parts.rules : null}
    </>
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
    <div className="p-3">
      <SettingCard>
        <SourceListRow item={selected} parts={parts} details={null} />
        {parts.detail}
      </SettingCard>
    </div>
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
