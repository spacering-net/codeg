"use client"

/**
 * Extension fields in the new-workspace and new-worktree forms (plan §8.5
 * `newWorkspaceItems`, phase two): selects, toggles and searches whose
 * choices become a patch to the form's draft (`newWorkspaceApply`), checked
 * by Codeg before it is applied.
 *
 * - Each enabled extension's declared items for the form's `target` show in
 *   a group headed by the extension's name; nothing renders (and nothing is
 *   asked) while the "Experimental: Extensions" switch is off or no extension
 *   declares an item for this form.
 * - The host's draft carries the form's fields only. Each extension keeps its
 *   own items' values here and gets only those in `draft.values`.
 * - Options: a select asks when it appears and again (debounced) whenever the
 *   form's fields change; a search asks (debounced) after the person stops
 *   typing, never mid-composition. An answer is used only when it is the
 *   item's latest request and the item is still shown (the dialog open, the
 *   same activation of the extension).
 * - Applying: choosing an option or flipping a toggle asks the extension for
 *   a patch; the part {@link checkNewWorkspacePatch} lets through goes to the
 *   form. Patches only fill fields: the person still confirms the form. A
 *   patch for a draft the form has moved on from (the person edited a field,
 *   or another patch was applied first) is dropped.
 * - Failures show as a line under the item; the form stays usable.
 *
 * Values start empty each time the dialog opens (the dialogs unmount their
 * content when closed).
 */

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react"
import { useTranslations } from "next-intl"
import { Check, Loader2 } from "lucide-react"

import {
  useEnabledExtensions,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { toErrorMessage } from "@/lib/app-error"
import { contribRequest } from "@/lib/extensions/api"
import { extErrorOf } from "@/lib/extensions/errors"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  CallOutcome,
  ExtensionContributions,
  InstanceId,
  MountDeclarations,
  NewWorkspaceApplyInput,
  NewWorkspaceApplyResult,
  NewWorkspaceDraft,
  NewWorkspaceItemContribution,
  NewWorkspaceOption,
  NewWorkspaceOptionsInput,
  NewWorkspaceOptionsResult,
  NewWorkspacePatch,
  NewWorkspaceTarget,
} from "@/lib/extensions/types.gen"

export interface ExtensionNewWorkspaceItemsProps {
  /** Which form. */
  target: NewWorkspaceTarget
  /** The form's draft now. */
  draft: NewWorkspaceDraft
  /** Applies a checked patch to the form. */
  onApplyPatch: (patch: NewWorkspacePatch) => void
}

/** How long a select waits after the form changes, and a search after the
 *  last keystroke, before asking the extension. */
export const NEW_WORKSPACE_DEBOUNCE_MS = 300

// ---------------------------------------------------------------------------
// Checking a patch (pure)
// ---------------------------------------------------------------------------

/** Characters `git check-ref-format` refuses anywhere in a name. */
const REF_FORBIDDEN_CHARS = "~^:?*[\\"

function isControlChar(code: number): boolean {
  return code < 0x20 || (code >= 0x7f && code <= 0x9f)
}

function hasControlChar(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    if (isControlChar(text.charCodeAt(i))) return true
  }
  return false
}

/**
 * Whether `name` is a valid git branch name by `git check-ref-format
 * --branch`'s rules: not empty, not `@`; no leading `-` or `/`, no trailing
 * `/`, `.` or `.lock`; no whitespace, control characters or any of
 * `~ ^ : ? * [ \`; no `..`, `@{` or `//`; no part (between slashes) that
 * starts with `.` or ends with `.lock`. A 40- or 64-digit hex commit id
 * passes too.
 */
export function isValidGitRefName(name: string): boolean {
  if (name.length === 0 || name === "@") return false
  if (name.startsWith("-") || name.startsWith("/")) return false
  if (name.endsWith("/") || name.endsWith(".") || name.endsWith(".lock")) {
    return false
  }
  if (name.includes("..") || name.includes("@{") || name.includes("//")) {
    return false
  }
  for (const char of name) {
    if (isControlChar(char.charCodeAt(0))) return false
    if (/\s/.test(char)) return false
    if (REF_FORBIDDEN_CHARS.includes(char)) return false
  }
  for (const part of name.split("/")) {
    if (part.startsWith(".") || part.endsWith(".lock")) return false
  }
  return true
}

const WINDOWS_DRIVE_PATH = /^[A-Za-z]:[\\/]/
const UNC_PATH = /^\\\\[^\\/]+[\\/][^\\/]+/

function isAbsolutePath(path: string): boolean {
  if (path.startsWith("\\\\")) return UNC_PATH.test(path)
  // `\dir` is relative to the current drive on Windows, a file name
  // elsewhere: neither is a place to put a workspace.
  if (path.startsWith("\\")) return false
  if (path.startsWith("/")) return true
  return WINDOWS_DRIVE_PATH.test(path)
}

/** A path part as Windows reads it: trailing dots and spaces dropped, and
 *  an alternate stream (`name:stream`) named by its file. */
function windowsPartName(part: string): string {
  return part.split(":")[0].replace(/[. ]+$/, "")
}

/**
 * Whether `path` (already trimmed) may fill a form's path: absolute (POSIX
 * `/…`, Windows `C:\…` or `C:/…`, UNC `\\server\share\…`), with no `..` part,
 * no part that is `.git` (any case), and no control characters.
 */
export function isAcceptablePath(path: string): boolean {
  if (path.length === 0 || hasControlChar(path)) return false
  if (!isAbsolutePath(path)) return false
  const parts = path.split(/[\\/]/)
  // The drive (`C:`) is the first part; Windows-style trimming only applies
  // to the parts after it.
  return parts.every((part, index) => {
    if (part === "..") return false
    if (part.toLowerCase() === ".git") return false
    if (index > 0 && windowsPartName(part).toLowerCase() === ".git") {
      return false
    }
    return true
  })
}

/** A patch path: surrounding spaces dropped, but a control character
 *  anywhere (a tab or newline at the ends included) refuses it. */
function patchPath(value: unknown): string | null {
  if (typeof value !== "string" || hasControlChar(value)) return null
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : null
}

/** A patch ref, checked exactly as the extension wrote it. */
function patchRef(value: unknown): string | null {
  return typeof value === "string" && isValidGitRefName(value) ? value : null
}

/** Checks a patch an extension proposed: absolute path, valid branch name,
 *  no other fields. `null` when nothing in it may be applied. */
export function checkNewWorkspacePatch(
  patch: NewWorkspacePatch,
  target: NewWorkspaceTarget
): NewWorkspacePatch | null {
  // The patch is the extension's data: read it as unknown JSON.
  const raw: Record<string, unknown> =
    patch !== null && typeof patch === "object" && !Array.isArray(patch)
      ? (patch as Record<string, unknown>)
      : {}
  const checked: NewWorkspacePatch = {}
  const path = patchPath(raw.path)
  if (path !== null && isAcceptablePath(path)) checked.path = path
  // The new-workspace form has no branch or starting point.
  if (target === "worktree") {
    const branch = patchRef(raw.branch)
    if (branch !== null && branch !== "HEAD") checked.branch = branch
    const baseRef = patchRef(raw.baseRef)
    if (baseRef !== null) checked.baseRef = baseRef
  }
  return Object.keys(checked).length > 0 ? checked : null
}

// ---------------------------------------------------------------------------
// Which items a form shows (pure)
// ---------------------------------------------------------------------------

/** One extension's items in a form. */
export interface NewWorkspaceItemGroup {
  extension: ExtensionContributions
  items: NewWorkspaceItemContribution[]
}

/** The snapshot's phase-two declarations (`ExtensionContributions.mounts`;
 *  the generated type gains the field when the schemas are re-exported). */
type ContributionsWithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

/** The items each extension declares for `target` (no `targets` = both
 *  forms), grouped by extension in the snapshot's order; extensions with no
 *  such item are left out. */
export function newWorkspaceItemGroups(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions> | null,
  target: NewWorkspaceTarget
): NewWorkspaceItemGroup[] {
  if (!extensions) return []
  const groups: NewWorkspaceItemGroup[] = []
  for (const extension of extensions.values()) {
    const declared =
      (extension as ContributionsWithMounts).mounts?.newWorkspaceItems ?? []
    const items = declared.filter(
      (item) =>
        !item.targets ||
        item.targets.length === 0 ||
        item.targets.includes(target)
    )
    if (items.length > 0) groups.push({ extension, items })
  }
  return groups
}

// ---------------------------------------------------------------------------
// The draft on the wire
// ---------------------------------------------------------------------------

/** The form's fields as a string: changes exactly when a field does, and
 *  carries the fields into effects without an object dependency. */
function draftKeyOf(draft: NewWorkspaceDraft): string {
  const fields: NewWorkspaceDraft = {
    target: draft.target,
    path: draft.path ?? null,
    branch: draft.branch ?? null,
    baseRef: draft.baseRef ?? null,
    repositoryPath: draft.repositoryPath ?? null,
  }
  return JSON.stringify(fields)
}

/** The draft one extension gets: the form's fields and its own values. */
function draftFor(
  draftKey: string,
  values: Record<string, unknown>
): NewWorkspaceDraft {
  const fields = JSON.parse(draftKey) as NewWorkspaceDraft
  return { ...fields, values: { ...values } }
}

function sameValue(a: unknown, b: unknown): boolean {
  if (a === b) return true
  try {
    return JSON.stringify(a) === JSON.stringify(b)
  } catch {
    return false
  }
}

function failureText(error: unknown): string {
  return extErrorOf(error)?.message ?? toErrorMessage(error)
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/** The extensions' fields of a new-workspace form. */
export function ExtensionNewWorkspaceItems(
  props: ExtensionNewWorkspaceItemsProps
) {
  const enabled = useExtensionUiEnabled()
  const extensions = useEnabledExtensions()
  const { target } = props
  const groups = useMemo(
    () => newWorkspaceItemGroups(extensions, target),
    [extensions, target]
  )
  if (!enabled || groups.length === 0) return null
  return <ItemGroups {...props} groups={groups} />
}

function ItemGroups({
  target,
  draft,
  onApplyPatch,
  groups,
}: ExtensionNewWorkspaceItemsProps & { groups: NewWorkspaceItemGroup[] }) {
  const draftKey = draftKeyOf(draft)
  // The draft's revision for patches, shared by every extension: it moves
  // when a field changes and when a patch is applied, and a patch asked for
  // at an older revision is dropped.
  const revisionRef = useRef(0)
  useLayoutEffect(() => {
    revisionRef.current += 1
  }, [draftKey])
  const currentRevision = useCallback(() => revisionRef.current, [])
  const advanceRevision = useCallback(() => {
    revisionRef.current += 1
  }, [])

  return (
    <div className="space-y-4">
      {groups.map(({ extension, items }) => (
        <ItemGroup
          // A new activation of the extension starts the group over, so
          // answers for the old one land nowhere.
          key={`${extension.instance}\n${extension.activation}`}
          extension={extension}
          items={items}
          target={target}
          draftKey={draftKey}
          currentRevision={currentRevision}
          advanceRevision={advanceRevision}
          onApplyPatch={onApplyPatch}
        />
      ))}
    </div>
  )
}

/** The draft's revision for patches (see `ItemGroups`). */
interface RevisionAccess {
  currentRevision: () => number
  advanceRevision: () => void
}

interface ItemContext extends RevisionAccess {
  instance: InstanceId
  target: NewWorkspaceTarget
  draftKey: string
  /** This extension's items' values now, by item id. */
  currentValues: () => Record<string, unknown>
  /** Records an item's value; returns all of this extension's values. */
  rememberValue: (itemId: string, value: unknown) => Record<string, unknown>
  /** Drops an item's value (its choice did not stick). */
  forgetValue: (itemId: string) => void
  onApplyPatch: (patch: NewWorkspacePatch) => void
}

function ItemGroup({
  extension,
  items,
  target,
  draftKey,
  currentRevision,
  advanceRevision,
  onApplyPatch,
}: RevisionAccess & {
  extension: ExtensionContributions
  items: NewWorkspaceItemContribution[]
  target: NewWorkspaceTarget
  draftKey: string
  onApplyPatch: (patch: NewWorkspacePatch) => void
}) {
  const t = useTranslations("extensions.B6")
  const extensionName = useExtensionName()
  const name = extensionName(extension)
  // Only this extension's values: another extension never sees them.
  const valuesRef = useRef<Record<string, unknown>>({})
  const currentValues = useCallback(() => valuesRef.current, [])
  const rememberValue = useCallback((itemId: string, value: unknown) => {
    valuesRef.current = { ...valuesRef.current, [itemId]: value }
    return valuesRef.current
  }, [])
  const forgetValue = useCallback((itemId: string) => {
    const next = { ...valuesRef.current }
    delete next[itemId]
    valuesRef.current = next
  }, [])
  const context: ItemContext = {
    instance: extension.instance,
    target,
    draftKey,
    currentValues,
    rememberValue,
    forgetValue,
    currentRevision,
    advanceRevision,
    onApplyPatch,
  }
  return (
    <div role="group" aria-label={name} className="space-y-3">
      <p className="truncate text-xs text-muted-foreground">
        {t("fromExtension", { name })}
      </p>
      {items.map((item) => {
        switch (item.control) {
          case "select":
            return <SelectItemField key={item.id} item={item} {...context} />
          case "toggle":
            return <ToggleItemField key={item.id} item={item} {...context} />
          case "search":
            return <SearchItemField key={item.id} item={item} {...context} />
          default:
            // A control this Codeg does not know (a newer manifest).
            return null
        }
      })}
    </div>
  )
}

type ItemFieldProps = ItemContext & { item: NewWorkspaceItemContribution }

/** Whether the item is still on screen (cleared on unmount). */
function useAlive(): RefObject<boolean> {
  const aliveRef = useRef(true)
  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])
  return aliveRef
}

/**
 * How a choice ended: its patch `applied` (or it had nothing to apply), it
 * `failed`, or it was `dropped` because the form moved on (`stale`: a newer
 * choice of the same item, or the item is gone — nothing to do).
 */
type ApplyResult = "applied" | "failed" | "dropped" | "stale"

/**
 * Choosing a value: remember it, ask the extension for a patch, apply the
 * checked part. `busy` while the item's latest request is out; `error` is
 * the line to show under the item.
 */
function useApply({
  item,
  instance,
  target,
  draftKey,
  rememberValue,
  currentRevision,
  advanceRevision,
  onApplyPatch,
}: ItemFieldProps) {
  const t = useTranslations("extensions.B6")
  const aliveRef = useAlive()
  const seqRef = useRef(0)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const apply = useCallback(
    async (value: unknown): Promise<ApplyResult> => {
      const values = rememberValue(item.id, value)
      seqRef.current += 1
      const seq = seqRef.current
      const revision = currentRevision()
      const input: NewWorkspaceApplyInput = {
        draft: draftFor(draftKey, values),
        value,
      }
      setBusy(true)
      setError(null)
      let outcome: CallOutcome
      try {
        outcome = await contribRequest({
          instance,
          kind: "newWorkspaceApply",
          id: item.id,
          input,
        })
      } catch (err) {
        outcome = {
          kind: "error",
          error: { code: 0, message: failureText(err) },
        }
      }
      if (!aliveRef.current || seq !== seqRef.current) return "stale"
      setBusy(false)
      // The form moved on while the extension thought: the answer (patch or
      // error) was for a draft that is gone.
      if (currentRevision() !== revision) return "dropped"
      if (outcome.kind === "error") {
        setError(t("applyFailed", { message: outcome.error.message }))
        return "failed"
      }
      const result = outcome.value as NewWorkspaceApplyResult | null
      const checked = checkNewWorkspacePatch(result?.patch ?? {}, target)
      if (checked) {
        advanceRevision()
        onApplyPatch(checked)
      }
      return "applied"
    },
    [
      item.id,
      instance,
      target,
      draftKey,
      rememberValue,
      currentRevision,
      advanceRevision,
      onApplyPatch,
      aliveRef,
      t,
    ]
  )

  return { apply, busy, error }
}

/** Label, description and error line around a control. */
function ItemFrame({
  controlId,
  descriptionId,
  item,
  busy,
  error,
  inline,
  children,
}: {
  controlId: string
  descriptionId: string
  item: NewWorkspaceItemContribution
  busy: boolean
  error: string | null
  /** The control sits on the label's line (a toggle). */
  inline?: boolean
  children: ReactNode
}) {
  const text = useExtensionText()
  const title = text(item.title) || item.id
  const description = text(item.description)
  const label = (
    <div className="flex min-w-0 items-center gap-1.5">
      <Label htmlFor={controlId} className="min-w-0 truncate">
        {title}
      </Label>
      {busy ? (
        <Loader2
          className="size-3 shrink-0 animate-spin text-muted-foreground"
          aria-hidden
        />
      ) : null}
    </div>
  )
  return (
    <div className="space-y-2">
      {inline ? (
        <div className="flex items-center justify-between gap-3">
          {label}
          {children}
        </div>
      ) : (
        <>
          {label}
          {children}
        </>
      )}
      {description ? (
        <p id={descriptionId} className="text-xs text-muted-foreground">
          {description}
        </p>
      ) : null}
      {error ? <p className="text-xs text-destructive">{error}</p> : null}
    </div>
  )
}

/** A drop-down of the options the extension lists for the draft now. */
function SelectItemField(props: ItemFieldProps) {
  const { item, instance, draftKey, currentValues, forgetValue } = props
  const t = useTranslations("extensions.B6")
  const text = useExtensionText()
  const controlId = useId()
  const descriptionId = useId()
  const aliveRef = useAlive()
  const { apply, busy, error: applyError } = useApply(props)
  const seqRef = useRef(0)
  const askedRef = useRef(false)
  // The form's fields as of the last commit: an answer for other fields is
  // stale even before the effect below has issued the newer request.
  const draftKeyRef = useRef(draftKey)
  useLayoutEffect(() => {
    draftKeyRef.current = draftKey
  }, [draftKey])
  const [answer, setAnswer] = useState<{
    draftKey: string
    options: NewWorkspaceOption[]
    error: string | null
  } | null>(null)
  const [chosen, setChosen] = useState<{ value: unknown } | null>(null)

  // Ask when the item appears, then (debounced) whenever the form's fields
  // change. A newer request makes every older answer stale.
  useEffect(() => {
    seqRef.current += 1
    const seq = seqRef.current
    const delay = askedRef.current ? NEW_WORKSPACE_DEBOUNCE_MS : 0
    const timer = setTimeout(() => {
      askedRef.current = true
      const input: NewWorkspaceOptionsInput = {
        draft: draftFor(draftKey, currentValues()),
      }
      const keep = () =>
        aliveRef.current &&
        seq === seqRef.current &&
        draftKey === draftKeyRef.current
      contribRequest({
        instance,
        kind: "newWorkspaceOptions",
        id: item.id,
        input,
      }).then(
        (outcome) => {
          if (!keep()) return
          if (outcome.kind === "error") {
            // The old list was for other fields: never offer it again.
            setAnswer({ draftKey, options: [], error: outcome.error.message })
            return
          }
          const result = outcome.value as NewWorkspaceOptionsResult | null
          setAnswer({ draftKey, options: result?.options ?? [], error: null })
        },
        (err: unknown) => {
          if (!keep()) return
          setAnswer({ draftKey, options: [], error: failureText(err) })
        }
      )
    }, delay)
    return () => clearTimeout(timer)
  }, [draftKey, instance, item.id, currentValues, aliveRef])

  const options = answer?.options ?? []
  const loading = answer === null || answer.draftKey !== draftKey
  const chosenIndex = chosen
    ? options.findIndex((option) => sameValue(option.value, chosen.value))
    : -1
  const placeholder =
    answer === null
      ? t("loading")
      : options.length === 0
        ? t("noOptions")
        : t("choose")
  const error = applyError
    ? applyError
    : answer?.error
      ? t("optionsFailed", { message: answer.error })
      : null

  return (
    <ItemFrame
      controlId={controlId}
      descriptionId={descriptionId}
      item={item}
      busy={busy || loading}
      error={error}
    >
      <Select
        // Radix wants string values: an option is its index in the list.
        value={chosenIndex >= 0 ? String(chosenIndex) : ""}
        onValueChange={(index) => {
          // A menu left open while the fields changed lists options for the
          // old fields: ignore a pick from it.
          if (loading) return
          const option = options[Number(index)]
          if (!option) return
          setChosen({ value: option.value })
          void apply(option.value).then((result) => {
            // The choice did not stick: clear it (and its value) so the
            // same option can be chosen again (Radix reports only changes).
            if (result === "dropped" || result === "failed") {
              forgetValue(item.id)
              setChosen(null)
            }
          })
        }}
        // The list shown is for the form as it was while a newer one loads:
        // nothing in it may be chosen until then.
        disabled={loading || options.length === 0}
      >
        <SelectTrigger
          id={controlId}
          className="w-full"
          aria-describedby={text(item.description) ? descriptionId : undefined}
        >
          <SelectValue placeholder={placeholder} />
        </SelectTrigger>
        <SelectContent>
          {options.map((option, index) => (
            <SelectItem key={index} value={String(index)}>
              <span className="flex min-w-0 flex-col">
                <span className="truncate">{option.title}</span>
                {option.description ? (
                  <span className="truncate text-xs text-muted-foreground">
                    {option.description}
                  </span>
                ) : null}
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </ItemFrame>
  )
}

/** An on/off switch: each flip asks for a patch with `true` or `false`. */
function ToggleItemField(props: ItemFieldProps) {
  const { item } = props
  const text = useExtensionText()
  const controlId = useId()
  const descriptionId = useId()
  const { apply, busy, error } = useApply(props)
  const [checked, setChecked] = useState(false)
  return (
    <ItemFrame
      controlId={controlId}
      descriptionId={descriptionId}
      item={item}
      busy={busy}
      error={error}
      inline
    >
      <Switch
        id={controlId}
        checked={checked}
        onCheckedChange={(next) => {
          setChecked(next)
          void apply(next)
        }}
        aria-describedby={text(item.description) ? descriptionId : undefined}
      />
    </ItemFrame>
  )
}

/** A search box: the extension lists results for what was typed; choosing
 *  one asks for a patch with its value. */
function SearchItemField(props: ItemFieldProps) {
  const { item, instance, draftKey, currentValues } = props
  const t = useTranslations("extensions.B6")
  const text = useExtensionText()
  const ime = useImeGuard()
  const controlId = useId()
  const descriptionId = useId()
  const listId = useId()
  const aliveRef = useAlive()
  const { apply, busy, error: applyError } = useApply(props)
  const [query, setQuery] = useState("")
  const [results, setResults] = useState<{
    draftKey: string
    options: NewWorkspaceOption[]
    error: string | null
  } | null>(null)
  const [searching, setSearching] = useState(false)
  const [chosen, setChosen] = useState<string | null>(null)
  const seqRef = useRef(0)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const composingRef = useRef(false)
  /** What the last search was (or will be) for. */
  const lastQueryRef = useRef("")
  // The form's fields at the time the debounce fires, not when typing began.
  const draftKeyRef = useRef(draftKey)
  useLayoutEffect(() => {
    draftKeyRef.current = draftKey
  }, [draftKey])

  useEffect(
    () => () => {
      if (timerRef.current) clearTimeout(timerRef.current)
    },
    []
  )

  const search = useCallback(
    (seq: number, typed: string) => {
      const requestKey = draftKeyRef.current
      const input: NewWorkspaceOptionsInput = {
        draft: draftFor(requestKey, currentValues()),
        query: typed,
      }
      // An answer counts only for the item's latest search and the form's
      // fields it was asked with (when those changed, the effect below has
      // already asked again).
      const latest = () => aliveRef.current && seq === seqRef.current
      setSearching(true)
      contribRequest({
        instance,
        kind: "newWorkspaceOptions",
        id: item.id,
        input,
      }).then(
        (outcome) => {
          if (!latest()) return
          setSearching(false)
          if (requestKey !== draftKeyRef.current) return
          if (outcome.kind === "error") {
            setResults({
              draftKey: requestKey,
              options: [],
              error: outcome.error.message,
            })
            return
          }
          const result = outcome.value as NewWorkspaceOptionsResult | null
          setResults({
            draftKey: requestKey,
            options: result?.options ?? [],
            error: null,
          })
        },
        (err: unknown) => {
          if (!latest()) return
          setSearching(false)
          if (requestKey !== draftKeyRef.current) return
          setResults({
            draftKey: requestKey,
            options: [],
            error: failureText(err),
          })
        }
      )
    },
    [instance, item.id, currentValues, aliveRef]
  )

  /** Stops a search that is waiting or on its way. */
  const cancelSearch = useCallback(() => {
    if (timerRef.current) clearTimeout(timerRef.current)
    timerRef.current = null
    seqRef.current += 1
  }, [])

  /** Search for `typed` once typing stops; an empty box clears the list. */
  const schedule = useCallback(
    (typed: string) => {
      cancelSearch()
      lastQueryRef.current = typed
      const seq = seqRef.current
      if (typed.trim().length === 0) {
        setSearching(false)
        setResults(null)
        return
      }
      timerRef.current = setTimeout(() => {
        timerRef.current = null
        search(seq, typed)
      }, NEW_WORKSPACE_DEBOUNCE_MS)
    },
    [cancelSearch, search]
  )

  // The form's fields changed: results for the old fields are not shown
  // (see `current` below); search the same text again for the new ones.
  const searchedKeyRef = useRef(draftKey)
  useEffect(() => {
    if (searchedKeyRef.current === draftKey) return
    searchedKeyRef.current = draftKey
    const typed = lastQueryRef.current
    if (composingRef.current || typed.trim().length === 0) return
    cancelSearch()
    const seq = seqRef.current
    timerRef.current = setTimeout(() => {
      timerRef.current = null
      search(seq, typed)
    }, NEW_WORKSPACE_DEBOUNCE_MS)
  }, [draftKey, cancelSearch, search])

  const choose = (option: NewWorkspaceOption) => {
    // Close the list; a search still on its way is no longer wanted.
    cancelSearch()
    setSearching(false)
    setResults(null)
    setChosen(option.title)
    void apply(option.value)
  }

  // Results for the form's fields now; older ones wait for the new search.
  const current = results && results.draftKey === draftKey ? results : null
  const options = current?.options ?? []
  const error = applyError
    ? applyError
    : current?.error
      ? t("optionsFailed", { message: current.error })
      : null

  return (
    <ItemFrame
      controlId={controlId}
      descriptionId={descriptionId}
      item={item}
      busy={busy || searching}
      error={error}
    >
      <Input
        id={controlId}
        type="search"
        value={query}
        placeholder={t("searchPlaceholder")}
        autoComplete="off"
        aria-controls={current ? listId : undefined}
        aria-describedby={text(item.description) ? descriptionId : undefined}
        onChange={(event) => {
          const next = event.target.value
          setQuery(next)
          if (!composingRef.current) schedule(next)
        }}
        onCompositionStart={(event) => {
          ime.props.onCompositionStart(event)
          composingRef.current = true
          // A search still waiting for the last keystroke would go out
          // mid-composition.
          cancelSearch()
        }}
        onCompositionEnd={(event) => {
          ime.props.onCompositionEnd()
          composingRef.current = false
          schedule(event.currentTarget.value)
        }}
        onKeyDown={(event) => {
          if (ime.isComposing(event)) return
          // Enter takes the first result; the dialog's own Enter handlers
          // are on other fields.
          if (event.key === "Enter" && options.length > 0) {
            event.preventDefault()
            choose(options[0])
          }
        }}
      />
      {chosen && !current ? (
        <p className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
          <Check className="size-3 shrink-0" aria-hidden />
          <span className="truncate">{t("chosen", { title: chosen })}</span>
        </p>
      ) : null}
      {current && !current.error ? (
        options.length === 0 ? (
          <p className="text-xs text-muted-foreground">{t("noResults")}</p>
        ) : (
          <ul
            id={listId}
            aria-label={t("resultsLabel", { title: text(item.title) })}
            className="max-h-40 overflow-y-auto rounded-md border"
          >
            {options.map((option, index) => (
              <li key={index}>
                <button
                  type="button"
                  className="flex w-full min-w-0 flex-col items-start px-2 py-1.5 text-start text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none"
                  onClick={() => choose(option)}
                >
                  <span className="w-full truncate">{option.title}</span>
                  {option.description ? (
                    <span className="w-full truncate text-xs text-muted-foreground">
                      {option.description}
                    </span>
                  ) : null}
                </button>
              </li>
            ))}
          </ul>
        )
      ) : null}
    </ItemFrame>
  )
}
