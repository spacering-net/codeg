"use client"

import { useCallback, useMemo, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ChevronDown, ExternalLink, Plus, Trash2 } from "lucide-react"

import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import { Badge } from "@/components/ui/badge"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { cn } from "@/lib/utils"
import {
  OPENCODE_PERMISSION_ACTIONS,
  OPENCODE_PERMISSION_KEYS,
  applyOpenCodeAutoAccept,
  clearOpenCodePermissions,
  effectiveOpenCodeDefault,
  isOpenCodeConfigEditable,
  normalizeOpenCodePermissionOrder,
  readOpenCodePermissions,
  setOpenCodeGlobalPermission,
  setOpenCodeKeyPermission,
  setOpenCodeKeyRules,
  type OpenCodePermissionAction,
  type OpenCodePermissionEntry,
  type OpenCodePermissionRule,
} from "@/lib/opencode-permissions"

/** Radix Select rejects "" as a value, so "not configured" needs a sentinel. */
const UNSET = "__opencode_permission_unset__"

const DOCS_URL = "https://opencode.ai/v2/docs/permissions"

/** Rule-capable keys get a fine-grained editor; the rest are action-only. */
const FINE_GRAINED = new Map(
  OPENCODE_PERMISSION_KEYS.map((meta) => [meta.key, meta])
)

function actionTone(action: OpenCodePermissionAction | null): string {
  if (action === "deny") return "text-destructive"
  if (action === "ask") return "text-amber-500"
  return ""
}

/** The rules of a key after a change, made of those it has by then. */
type RulesChange = (rules: OpenCodePermissionRule[]) => OpenCodePermissionRule[]

/**
 * Everything the fine-grained rule list needs, bundled so the two `PermissionRow`
 * call sites stay readable. Only one key is expanded at a time, so a single
 * shared draft row and a single in-flight pattern edit are enough.
 */
interface RuleEditor {
  draftPattern: string
  draftAction: OpenCodePermissionAction
  editingRule: { index: number; text: string } | null
  onDraftPatternChange: (value: string) => void
  onDraftActionChange: (value: OpenCodePermissionAction) => void
  onPatternEdit: (index: number, text: string) => void
  /** Stores the retyped pattern, unless it can't be. */
  onPatternEditEnd: (entry: OpenCodePermissionEntry) => void
  onRulesChange: (key: string, change: RulesChange) => void
  onAddRule: (entry: OpenCodePermissionEntry) => void
}

/**
 * Visual editor for OpenCode 2's `permissions` rules in its config file.
 *
 * The rules are an ordered list where the last match wins; the editor shows
 * them grouped: a global default (the `*` action's `*` rule), a base effect
 * per action, and each action's resource rules. The headline control is the
 * auto-accept switch, which writes one `{action: "*", resource: "*", effect:
 * "allow"}` rule so no tool call stops for approval. 1.x's `permission` and
 * `tools` keys are read the way OpenCode reads them and rewritten as
 * `permissions` by the next edit.
 *
 * The component is stateless with respect to the config: it renders whatever
 * `configText` says and hands each change back through `onChange`, as a
 * function of the document that is stored when it is written.
 * Only the in-progress inputs are local. The rows round-trip because the writer
 * emits rules in the grouped order. A list written in another order is read-only until Fix
 * order (or the native JSON) puts it in that order.
 */
export function OpenCodePermissionsSection({
  configText,
  onChange,
}: {
  configText: string
  onChange: (change: (configText: string) => string) => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const view = useMemo(() => readOpenCodePermissions(configText), [configText])
  const editable = isOpenCodeConfigEditable(configText)
  // Rules written in another order than the rows show would be rewritten in
  // the shown order by any edit, changing what untouched rules decide. The
  // rows wait for Fix order (or a fix in the native JSON).
  const locked = !editable || view.invalid || view.orderingUnsafe

  const [expandedKey, setExpandedKey] = useState<string | null>(null)
  const [draftPattern, setDraftPattern] = useState("")
  const [draftAction, setDraftAction] =
    useState<OpenCodePermissionAction>("allow")
  /**
   * Text of the pattern currently being retyped, held apart from the config
   * until the field is left: every rewrite of the document is a save.
   */
  const [editingRule, setEditingRule] = useState<{
    index: number
    text: string
  } | null>(null)

  const actionLabel = useCallback(
    (action: OpenCodePermissionAction) =>
      action === "allow"
        ? t("openCode.permissions.actionAllow")
        : action === "ask"
          ? t("openCode.permissions.actionAsk")
          : t("openCode.permissions.actionDeny"),
    [t]
  )

  /**
   * One-line "what does this key gate" blurbs, spelled out rather than looked
   * up with a template literal: next-intl types messages off `en.json`, so a
   * dynamic key would not typecheck.
   */
  const keyHints = useMemo<Record<string, string>>(
    () => ({
      shell: t("openCode.permissions.keys.shell"),
      edit: t("openCode.permissions.keys.edit"),
      read: t("openCode.permissions.keys.read"),
      external_directory: t("openCode.permissions.keys.external_directory"),
      subagent: t("openCode.permissions.keys.subagent"),
      skill: t("openCode.permissions.keys.skill"),
      webfetch: t("openCode.permissions.keys.webfetch"),
      websearch: t("openCode.permissions.keys.websearch"),
      glob: t("openCode.permissions.keys.glob"),
      grep: t("openCode.permissions.keys.grep"),
      execute: t("openCode.permissions.keys.execute"),
      opencode_api: t("openCode.permissions.keys.opencode_api"),
      question: t("openCode.permissions.keys.question"),
      todowrite: t("openCode.permissions.keys.todowrite"),
    }),
    [t]
  )

  const toggleExpanded = useCallback((key: string) => {
    setDraftPattern("")
    setDraftAction("allow")
    setEditingRule(null)
    setExpandedKey((current) => (current === key ? null : key))
  }, [])

  const handleGlobalChange = useCallback(
    (value: string) => {
      onChange((now) =>
        setOpenCodeGlobalPermission(
          now,
          value === UNSET ? null : (value as OpenCodePermissionAction)
        )
      )
    },
    [onChange]
  )

  const handleKeyChange = useCallback(
    (key: string, value: string) => {
      onChange((now) =>
        setOpenCodeKeyPermission(
          now,
          key,
          value === UNSET ? null : (value as OpenCodePermissionAction)
        )
      )
    },
    [onChange]
  )

  const handleRulesChange = useCallback(
    (key: string, change: RulesChange) => {
      onChange((now) => {
        const entry = readOpenCodePermissions(now).entries.find(
          (one) => one.key === key
        )
        return setOpenCodeKeyRules(now, key, change(entry?.rules ?? []))
      })
    },
    [onChange]
  )

  /**
   * Stores a retyped pattern. One that can't be stored — blank, or colliding
   * with a sibling pattern, either would swallow the row — snaps back.
   */
  const handlePatternEditEnd = useCallback(
    (entry: OpenCodePermissionEntry) => {
      if (!editingRule) return
      setEditingRule(null)
      const { index, text } = editingRule
      const pattern = text.trim()
      if (!pattern || entry.rules.some((rule) => rule.pattern === pattern)) {
        return
      }
      const from = entry.rules[index]?.pattern
      handleRulesChange(entry.key, (rules) =>
        rules.map((rule) =>
          rule.pattern === from ? { ...rule, pattern } : rule
        )
      )
    },
    [editingRule, handleRulesChange]
  )

  const handleAddRule = useCallback(
    (entry: OpenCodePermissionEntry) => {
      const pattern = draftPattern.trim()
      if (!pattern) return
      handleRulesChange(entry.key, (rules) => [
        ...rules,
        { pattern, action: draftAction },
      ])
      setDraftPattern("")
    },
    [draftAction, draftPattern, handleRulesChange]
  )

  const ruleEditor = useMemo<RuleEditor>(
    () => ({
      draftPattern,
      draftAction,
      editingRule,
      onDraftPatternChange: setDraftPattern,
      onDraftActionChange: setDraftAction,
      onPatternEdit: (index, text) => setEditingRule({ index, text }),
      onPatternEditEnd: handlePatternEditEnd,
      onRulesChange: handleRulesChange,
      onAddRule: handleAddRule,
    }),
    [
      draftAction,
      draftPattern,
      editingRule,
      handleAddRule,
      handlePatternEditEnd,
      handleRulesChange,
    ]
  )

  const knownEntries = view.entries.filter((entry) => !entry.custom)
  const customEntries = view.entries.filter((entry) => entry.custom)

  return (
    <>
      <SettingGroup
        title={t("openCode.permissions.title")}
        description={t("openCode.permissions.description")}
        control={
          <BrowserLink
            href={DOCS_URL}
            className="inline-flex items-center gap-1 text-xs text-primary hover:underline"
          >
            {t("openCode.permissions.docsLink")}
            <ExternalLink className="size-3" aria-hidden="true" />
          </BrowserLink>
        }
      >
        <SettingCard>
          {editable ? null : (
            <Warning>{t("openCode.permissions.unparsableConfig")}</Warning>
          )}
          {editable && view.invalid ? (
            <Warning>{t("openCode.permissions.invalidBlock")}</Warning>
          ) : null}
          {editable && !view.invalid && view.orderingUnsafe ? (
            <Warning
              action={
                view.orderingFixable ? (
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    onClick={() => onChange(normalizeOpenCodePermissionOrder)}
                  >
                    {t("openCode.permissions.fixOrder")}
                  </Button>
                ) : null
              }
            >
              {view.orderingFixable
                ? t("openCode.permissions.orderingUnsafe")
                : t("openCode.permissions.orderingUnsafeManual")}{" "}
              {t("openCode.permissions.orderingLocked")}
            </Warning>
          ) : null}
          {editable && view.agentOverrides.length > 0 ? (
            <Warning>
              {t("openCode.permissions.agentOverrides", {
                agents: view.agentOverrides.join(", "),
              })}
            </Warning>
          ) : null}

          {/* The headline knob. */}
          <SettingRow
            title={t("openCode.permissions.autoAcceptTitle")}
            description={t("openCode.permissions.autoAcceptHint")}
            htmlFor="opencode-auto-accept"
            control={
              <Switch
                id="opencode-auto-accept"
                checked={view.autoAcceptAll}
                // Auto-accept replaces every rule, so it stays available while
                // the order is off (it is never on then: see `autoAcceptAll`).
                disabled={!editable || view.invalid}
                onCheckedChange={(checked) => {
                  // Off only drops the global "*" — anything the user set per
                  // tool survives, and a block that held nothing else
                  // disappears anyway.
                  onChange((now) =>
                    checked
                      ? applyOpenCodeAutoAccept(now)
                      : setOpenCodeGlobalPermission(now, null)
                  )
                }}
              />
            }
          />

          <SettingRow
            title={t("openCode.permissions.globalLabel")}
            description={t("openCode.permissions.globalHint")}
            descriptionBelow
            control={
              <Select
                value={view.globalAction ?? UNSET}
                disabled={locked}
                onValueChange={handleGlobalChange}
              >
                <SelectTrigger
                  size="sm"
                  className="w-60"
                  aria-label={t("openCode.permissions.globalLabel")}
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent align="end">
                  <SelectItem value={UNSET}>
                    {t("openCode.permissions.actionUnset")}
                  </SelectItem>
                  {OPENCODE_PERMISSION_ACTIONS.map((action) => (
                    <SelectItem key={action} value={action}>
                      {actionLabel(action)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            }
          />
        </SettingCard>
      </SettingGroup>

      <SettingGroup
        title={t("openCode.permissions.perToolTitle")}
        description={
          editable && !view.invalid && view.legacy
            ? t("openCode.permissions.legacyRules")
            : undefined
        }
        control={
          <Button
            type="button"
            size="xs"
            variant="outline"
            // Deliberately not gated on `view.invalid`: wiping the block is the
            // one repair the visual editor can still offer for a broken one.
            disabled={!editable || view.shape === "unset"}
            onClick={() => onChange(clearOpenCodePermissions)}
          >
            {t("openCode.permissions.reset")}
          </Button>
        }
      >
        <SettingCard>
          {knownEntries.map((entry) => (
            <PermissionRow
              key={entry.key}
              entry={entry}
              label={entry.key}
              hint={keyHints[entry.key] ?? ""}
              fineGrained={FINE_GRAINED.get(entry.key)?.fineGrained ?? false}
              patternExample={
                FINE_GRAINED.get(entry.key)?.patternExample ?? "*"
              }
              inheritLabel={t("openCode.permissions.actionInherit", {
                action: actionLabel(
                  effectiveOpenCodeDefault(entry.key, view.globalAction)
                ),
              })}
              actionLabel={actionLabel}
              expanded={expandedKey === entry.key}
              locked={locked}
              ruleEditor={ruleEditor}
              onToggleExpanded={toggleExpanded}
              onActionChange={handleKeyChange}
            />
          ))}
        </SettingCard>
      </SettingGroup>

      {customEntries.length > 0 ? (
        <SettingGroup title={t("openCode.permissions.customKeys")}>
          <SettingCard>
            {customEntries.map((entry) => (
              <PermissionRow
                key={entry.key}
                entry={entry}
                label={entry.key}
                hint={
                  entry.key === "*"
                    ? t("openCode.permissions.allToolsResourcesHint")
                    : t("openCode.permissions.customKeyHint")
                }
                fineGrained
                patternExample="*"
                baseEditable={entry.key !== "*"}
                inheritLabel={t("openCode.permissions.actionInherit", {
                  action: actionLabel(
                    effectiveOpenCodeDefault(entry.key, view.globalAction)
                  ),
                })}
                actionLabel={actionLabel}
                expanded={expandedKey === entry.key}
                locked={locked}
                ruleEditor={ruleEditor}
                onToggleExpanded={toggleExpanded}
                onActionChange={handleKeyChange}
              />
            ))}
          </SettingCard>
        </SettingGroup>
      ) : null}
    </>
  )
}

/** A row of the card: what is wrong with the rules as they are written. */
function Warning({
  children,
  action,
}: {
  children: ReactNode
  action?: ReactNode
}) {
  return (
    <div className="flex items-start justify-between gap-3 p-3">
      <p className="min-w-0 text-xs leading-5 text-amber-600 dark:text-amber-400">
        {children}
      </p>
      {action ? <div className="shrink-0">{action}</div> : null}
    </div>
  )
}

/** One tool's row: base action Select plus, when supported, a rule editor. */
function PermissionRow({
  entry,
  label,
  hint,
  fineGrained,
  patternExample,
  inheritLabel,
  actionLabel,
  expanded,
  locked,
  ruleEditor,
  onToggleExpanded,
  onActionChange,
  baseEditable = true,
}: {
  entry: OpenCodePermissionEntry
  label: string
  hint: string
  fineGrained: boolean
  patternExample: string
  inheritLabel: string
  actionLabel: (action: OpenCodePermissionAction) => string
  expanded: boolean
  locked: boolean
  ruleEditor: RuleEditor
  onToggleExpanded: (key: string) => void
  onActionChange: (key: string, value: string) => void
  /** False for the `*` row, whose base effect is the global default above. */
  baseEditable?: boolean
}) {
  const t = useTranslations("AcpAgentSettings")
  const { draftPattern, draftAction, editingRule } = ruleEditor
  const trimmedDraft = draftPattern.trim()
  const duplicate =
    trimmedDraft.length > 0 &&
    entry.rules.some((rule) => rule.pattern === trimmedDraft)
  const editedText = editingRule?.text.trim() ?? ""
  // The retyped pattern is refused while it is blank or already taken.
  const editRejected =
    editingRule !== null &&
    (editedText.length === 0 ||
      entry.rules.some(
        (rule, i) => i !== editingRule.index && rule.pattern === editedText
      ))

  return (
    <Collapsible
      open={expanded}
      onOpenChange={() => onToggleExpanded(entry.key)}
    >
      <div>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5 px-3 py-2">
          <div className="flex min-w-0 flex-[1_1_9rem] flex-col">
            <span className="truncate font-mono text-xs leading-5">
              {label}
            </span>
            <span className="text-xs leading-5 text-muted-foreground">
              {hint}
            </span>
          </div>
          {entry.rules.length > 0 && (
            <Badge variant="secondary">
              {t("openCode.permissions.ruleCount", {
                count: entry.rules.length,
              })}
            </Badge>
          )}
          {baseEditable && (
            <Select
              value={entry.action ?? UNSET}
              disabled={locked}
              onValueChange={(value) => onActionChange(entry.key, value)}
            >
              <SelectTrigger
                size="sm"
                className={cn("w-40", actionTone(entry.action))}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent align="end">
                <SelectItem value={UNSET}>{inheritLabel}</SelectItem>
                {OPENCODE_PERMISSION_ACTIONS.map((action) => (
                  <SelectItem key={action} value={action}>
                    {actionLabel(action)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
          {fineGrained ? (
            <CollapsibleTrigger asChild>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="size-7 shrink-0"
                disabled={locked}
                aria-label={t("openCode.permissions.rulesToggle", {
                  tool: entry.key,
                })}
              >
                <ChevronDown
                  className={cn(
                    "size-3.5 text-muted-foreground transition-transform",
                    expanded && "rotate-180"
                  )}
                />
              </Button>
            </CollapsibleTrigger>
          ) : (
            // Its room, so that the selects stand in one column.
            <span aria-hidden className="size-7 shrink-0" />
          )}
        </div>

        {fineGrained && (
          <CollapsibleContent className="px-3 pb-3">
            <div className="space-y-2">
              <p className="text-xs leading-5 text-muted-foreground">
                {t("openCode.permissions.rulesHint")}
              </p>

              {entry.rules.length === 0 ? (
                <p className="text-xs leading-5 text-muted-foreground">
                  {t("openCode.permissions.noRules")}
                </p>
              ) : (
                entry.rules.map((rule, index) => (
                  // Keyed by position: the pattern is what the input edits.
                  <div className="flex items-center gap-2" key={index}>
                    <Input
                      className={cn(
                        "h-8 flex-1 font-mono text-xs",
                        editingRule?.index === index &&
                          editRejected &&
                          "border-destructive/50"
                      )}
                      disabled={locked}
                      value={
                        editingRule?.index === index
                          ? editingRule.text
                          : rule.pattern
                      }
                      placeholder={patternExample}
                      onChange={(event) =>
                        ruleEditor.onPatternEdit(index, event.target.value)
                      }
                      onBlur={() => ruleEditor.onPatternEditEnd(entry)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") event.currentTarget.blur()
                      }}
                    />
                    <Select
                      value={rule.action}
                      disabled={locked}
                      onValueChange={(value) =>
                        ruleEditor.onRulesChange(entry.key, (rules) =>
                          rules.map((one) =>
                            one.pattern === rule.pattern
                              ? {
                                  ...one,
                                  action: value as OpenCodePermissionAction,
                                }
                              : one
                          )
                        )
                      }
                    >
                      <SelectTrigger
                        size="sm"
                        className={cn("w-32", actionTone(rule.action))}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent align="end">
                        {OPENCODE_PERMISSION_ACTIONS.map((action) => (
                          <SelectItem key={action} value={action}>
                            {actionLabel(action)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="size-7 shrink-0 text-muted-foreground hover:text-destructive"
                      disabled={locked}
                      onClick={() =>
                        ruleEditor.onRulesChange(entry.key, (rules) =>
                          rules.filter((one) => one.pattern !== rule.pattern)
                        )
                      }
                      aria-label={t("openCode.permissions.deleteRule", {
                        pattern: rule.pattern,
                      })}
                    >
                      <Trash2 className="size-3.5" />
                    </Button>
                  </div>
                ))
              )}

              <div className="flex items-center gap-2">
                <Input
                  className="h-8 flex-1 font-mono text-xs"
                  disabled={locked}
                  value={draftPattern}
                  placeholder={patternExample}
                  onChange={(event) =>
                    ruleEditor.onDraftPatternChange(event.target.value)
                  }
                  onKeyDown={(event) => {
                    if (event.key !== "Enter") return
                    event.preventDefault()
                    if (!duplicate) ruleEditor.onAddRule(entry)
                  }}
                />
                <Select
                  value={draftAction}
                  disabled={locked}
                  onValueChange={(value) =>
                    ruleEditor.onDraftActionChange(
                      value as OpenCodePermissionAction
                    )
                  }
                >
                  <SelectTrigger size="sm" className="w-32">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent align="end">
                    {OPENCODE_PERMISSION_ACTIONS.map((action) => (
                      <SelectItem key={action} value={action}>
                        {actionLabel(action)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="shrink-0"
                  disabled={locked || !trimmedDraft || duplicate}
                  onClick={() => ruleEditor.onAddRule(entry)}
                >
                  <Plus aria-hidden />
                  {t("openCode.permissions.addRule")}
                </Button>
              </div>
              {(duplicate || editRejected) && (
                <p className="text-xs leading-5 text-destructive">
                  {editRejected && editedText.length === 0
                    ? t("openCode.permissions.blankRule")
                    : t("openCode.permissions.duplicateRule")}
                </p>
              )}
            </div>
          </CollapsibleContent>
        )}
      </div>
    </Collapsible>
  )
}
