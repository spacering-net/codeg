"use client"

import { useId, type ReactNode } from "react"
import { useLocale, useTranslations } from "next-intl"

import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  NEW_SESSION_RULES,
  WHEN_OUT_RULES,
  type AgentInstanceId,
  type KindSources,
  type NewSessionRule,
  type OnceBack,
  type SourcePolicy,
  type WhenOut,
} from "@/lib/agent-contract"
import { findSource } from "@/lib/source-label"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

import { useSourceLine } from "./source-status"
import {
  afterLine,
  billingOf,
  isUsable,
  quotaIsRead,
  startLine,
  type SourceItem,
} from "./source-view"

/** Rules that go by what is left of a limit. */
const BY_QUOTA: ReadonlySet<NewSessionRule | WhenOut> = new Set([
  "most_left",
  "soonest_reset",
  "switch_most_left",
] as const)

const KEPT_SHARES = [0, 20, 50] as const

/** The select's value for a source background work is fixed to. */
const FIXED = "fixed:"

/**
 * What a new conversation starts on now and what happens when that is used
 * up; with one source, only when nothing would be picked. Then, with two or
 * more, the questions those lines follow from.
 */
export function SourceRules({
  current,
  items,
  policy,
  onChange,
}: {
  current: KindSources
  items: SourceItem[]
  /** The policy as last chosen, saved or on its way. */
  policy: SourcePolicy
  onChange: (policy: SourcePolicy) => void
}) {
  const t = useTranslations("SourceSettings.rules")
  const several = items.length > 1
  const preview = (
    <Preview
      current={current}
      items={items}
      policy={policy}
      several={several}
    />
  )
  if (!several) {
    return <SettingCard className="empty:hidden">{preview}</SettingCard>
  }
  return (
    <SettingGroup title={t("title")}>
      <SettingCard>
        {preview}
        <Questions
          current={current}
          items={items}
          policy={policy}
          onChange={onChange}
        />
      </SettingCard>
    </SettingGroup>
  )
}

function Preview({
  current,
  items,
  policy,
  several,
}: {
  current: KindSources
  items: SourceItem[]
  policy: SourcePolicy
  several: boolean
}) {
  const t = useTranslations("SourceSettings.preview")
  const now = useNow(60_000)
  const start = startLine(current.next, items)
  if (!start || (!several && start.type === "picked")) return null
  return (
    <div role="status" className="space-y-0.5 p-3 text-sm">
      {start.type === "picked" ? (
        <>
          <Picked current={current} item={start.item} now={now} />
          <After
            from={start.item}
            items={items}
            policy={policy}
            byLeft={current.by_left}
            now={now}
          />
        </>
      ) : start.type === "ask" ? (
        <p>{t("asks", { names: start.names.join(t("separator")) })}</p>
      ) : (
        <p>{t(start.type)}</p>
      )}
    </div>
  )
}

function Picked({
  current,
  item,
  now,
}: {
  current: KindSources
  item: SourceItem
  now: number
}) {
  const t = useTranslations("SourceSettings.preview")
  const line = useSourceLine()
  const { next } = current
  // Picked although it seems used up: nothing better is left, and that is
  // what there is to know about it.
  const why = !isUsable(item)
    ? line(item, now)
    : next.type === "picked" && next.reason.type === "rule"
      ? t(`why.${next.reason.rule}`)
      : t("why.only")
  return (
    <p>
      {t.rich("starts", {
        name: item.name,
        why,
        b: (chunks) => <b className="font-semibold">{chunks}</b>,
        mut: (chunks) => (
          <span className="text-muted-foreground">{chunks}</span>
        ),
      })}
    </p>
  )
}

function After({
  from,
  items,
  policy,
  byLeft,
  now,
}: {
  from: SourceItem
  items: SourceItem[]
  policy: SourcePolicy
  byLeft: KindSources["by_left"]
  now: number
}) {
  const t = useTranslations("SourceSettings.preview")
  const locale = useLocale()
  const after = afterLine(from, items, policy, now, byLeft)
  // Money runs out, a limit is used up.
  const once = billingOf(from.source) === "metered" ? "noMoney" : "usedUp"
  let then: string
  switch (after.type) {
    case "switch":
    case "ask":
      then = t(`then.${after.type}`, { name: after.to.name })
      break
    case "wait":
      then = after.until
        ? t("then.waitUntil", {
            time: resetClock(Date.parse(after.until), now, locale),
          })
        : t("then.wait")
      break
    default:
      then = t(`then.${after.type}`)
  }
  return <p className="text-xs text-muted-foreground">{t(once, { then })}</p>
}

function Questions({
  current,
  items,
  policy,
  onChange,
}: {
  current: KindSources
  items: SourceItem[]
  policy: SourcePolicy
  onChange: (policy: SourcePolicy) => void
}) {
  const t = useTranslations("SourceSettings.rules")
  const byQuota = quotaIsRead(items)
  const change = (patch: Partial<SourcePolicy>) =>
    onChange({ ...policy, ...patch })
  const switches =
    policy.when_out === "switch_in_order" ||
    policy.when_out === "switch_most_left"
  const { background } = policy
  const fixedTo =
    background.type === "fixed"
      ? (findSource([current], background.instance)?.id ?? background.instance)
      : null

  return (
    <>
      <Question
        title={t("newSession")}
        note={byQuota ? undefined : t("noQuota")}
        value={policy.new_session}
        onChange={(value) => change({ new_session: value as NewSessionRule })}
        options={NEW_SESSION_RULES.map((rule) => ({
          value: rule,
          label: t(`new_session.${rule}`),
          disabled: BY_QUOTA.has(rule) && !byQuota,
        }))}
      />
      <Question
        title={t("whenOut")}
        note={t("whenOutHint")}
        value={policy.when_out}
        onChange={(value) => change({ when_out: value as WhenOut })}
        options={WHEN_OUT_RULES.map((rule) => ({
          value: rule,
          label: t(`when_out.${rule}`),
          disabled: BY_QUOTA.has(rule) && !byQuota,
        }))}
      />
      {switches ? (
        <Question
          nested
          title={t("onceBack")}
          value={policy.once_back}
          onChange={(value) => change({ once_back: value as OnceBack })}
          options={(["stay", "go_back"] as const).map((rule) => ({
            value: rule,
            label: t(`once_back.${rule}`),
          }))}
        />
      ) : null}
      <Question
        title={t("background")}
        value={fixedTo ? `${FIXED}${fixedTo}` : background.type}
        onChange={(value) =>
          change({
            background: value.startsWith(FIXED)
              ? {
                  type: "fixed",
                  instance: value.slice(FIXED.length) as AgentInstanceId,
                }
              : value === "as_parent"
                ? { type: "as_parent" }
                : { type: "as_new_sessions" },
          })
        }
        options={[
          { value: "as_new_sessions", label: t("backgroundAsNew") },
          { value: "as_parent", label: t("backgroundAsParent") },
          // One turned off can't be chosen; one that was before is shown for
          // what it is.
          ...items
            .filter(({ source }) => source.enabled || source.id === fixedTo)
            .map(({ source, name }) => ({
              value: `${FIXED}${source.id}`,
              label: source.enabled
                ? t("backgroundFixed", { name })
                : t("backgroundFixedOff", { name }),
              disabled: !source.enabled,
            })),
        ]}
      />
      <Question
        nested
        title={t("keepForMe")}
        note={byQuota ? t("keepForMeHint") : t("noQuotaKeep")}
        value={String(policy.keep_for_me ?? 0)}
        onChange={(value) => change({ keep_for_me: Number(value) })}
        options={KEPT_SHARES.map((share) => ({
          value: String(share),
          label: share === 0 ? t("keepNothing") : `${share}%`,
          disabled: share > 0 && !byQuota,
        }))}
      />
    </>
  )
}

function Question({
  title,
  note,
  nested = false,
  value,
  options,
  onChange,
}: {
  title: string
  note?: ReactNode
  /** It belongs to the question above it. */
  nested?: boolean
  value: string
  options: { value: string; label: string; disabled?: boolean }[]
  onChange: (value: string) => void
}) {
  const id = useId()
  return (
    <SettingRow
      htmlFor={id}
      title={title}
      description={note}
      descriptionBelow
      className={nested ? "ps-8" : undefined}
      control={
        <Select value={value} onValueChange={onChange}>
          <SelectTrigger id={id} size="sm" className="w-60 bg-background">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper" align="end">
            {options.map((option) => (
              <SelectItem
                key={option.value}
                value={option.value}
                disabled={option.disabled}
              >
                {option.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      }
    />
  )
}
