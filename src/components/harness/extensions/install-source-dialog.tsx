"use client"

/**
 * "Install from a source" (prototype ③): one input that recognizes npm
 * names, GitHub addresses, local paths and archive URLs as the user types
 * (`extensions_parse_source`, debounced, offline), then previews
 * (`extensions_preview_install`) and hands the staged preview on. Export
 * name and props are final.
 */

import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import { MachineText } from "@/components/harness/machine-text"
import { McpDialogFrame } from "@/components/harness/mcp/mcp-dialog-frame"
import { FailureNote } from "@/components/harness/skills/skill-bits"
import { useOptionalHarnessView } from "@/contexts/harness-view-context"
import { discardPreview, parseSource } from "@/lib/extensions/api"
import type {
  InstallPreviewResponse,
  SourceSpec,
} from "@/lib/extensions/types.gen"
import {
  ensureExtensionSources,
  EXTENSION_SOURCES,
  extMessageOf,
  forgetPreviewOrigin,
  stagePreview,
} from "./extensions-state"

export interface InstallFromSourceDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** A preview is staged: show the consent dialog for it. */
  onPreviewed: (staged: InstallPreviewResponse) => void
}

/** How long typing has to pause before the input is recognized. */
const PARSE_DEBOUNCE_MS = 300

type Recognition =
  | { phase: "empty" }
  | { phase: "parsing"; input: string }
  | { phase: "recognized"; input: string; spec: SourceSpec }
  | { phase: "invalid"; input: string; message: string }

/** What a recognized source is, in a few words, and what it points at. */
function useSpecWords() {
  const t = useTranslations("extensions.U1")
  return (spec: SourceSpec): { kind: string; detail: string; note: string } => {
    switch (spec.kind) {
      case "npm": {
        const selector = spec.selector
        const version =
          selector?.kind === "exact"
            ? selector.version
            : selector?.kind === "tag"
              ? selector.tag
              : null
        return {
          kind: t("install.kinds.npm"),
          detail: version ? `${spec.package}@${version}` : spec.package,
          note:
            selector?.kind === "exact"
              ? t("install.notes.npmExact")
              : t("install.notes.npmTag", { tag: version ?? "latest" }),
        }
      }
      case "github": {
        const path = [spec.owner, spec.repo, spec.subdir]
          .filter((part): part is string => Boolean(part))
          .join("/")
        return {
          kind: spec.ref
            ? t("install.kinds.githubRef", { ref: spec.ref })
            : t("install.kinds.github"),
          detail: `${spec.host}/${path}`,
          note: spec.ref
            ? t("install.notes.githubRef")
            : t("install.notes.githubDefault"),
        }
      }
      case "dir":
        return {
          kind: t("install.kinds.dir"),
          detail: spec.path,
          note: t("install.notes.dir"),
        }
      case "archive":
        return {
          kind: t("install.kinds.archive"),
          detail: spec.url,
          note: spec.sha256
            ? t("install.notes.archivePinned")
            : t("install.notes.archive"),
        }
      case "srn":
        return {
          kind: t("install.kinds.srn"),
          detail: spec.itemRef,
          note: "",
        }
      case "index":
        return {
          kind: t("install.kinds.index"),
          detail: `${spec.expect.id}@${spec.expect.version}`,
          note: "",
        }
      default:
        return { kind: t("install.kinds.other"), detail: "", note: "" }
    }
  }
}

/** The anonymous-access hint for a GitHub source on a host without an
 *  account (the sources view says which hosts have one). */
function GithubAccountHint({ host }: { host: string }) {
  const t = useTranslations("extensions.U1")
  const view = useOptionalHarnessView()
  const slots = view?.slots ?? null
  const subscribe = useCallback(
    (listener: () => void) =>
      slots ? slots.subscribe(EXTENSION_SOURCES, listener) : () => {},
    [slots]
  )
  const read = useCallback(
    () => (slots ? slots.get(EXTENSION_SOURCES) : null),
    [slots]
  )
  const sources = useSyncExternalStore(subscribe, read, read)
  useEffect(() => {
    if (slots) ensureExtensionSources(slots)
  }, [slots])
  const hosts = sources?.value?.github
  if (!hosts) return null
  const account = hosts.find((entry) => entry.host === host)
  if (account?.username && !account.problem) return null
  return (
    <p className="text-xs text-muted-foreground">
      {account?.problem
        ? t("install.githubProblem", { problem: account.problem })
        : t("install.githubAnonymous")}
    </p>
  )
}

export function InstallFromSourceDialog({
  open,
  onOpenChange,
  onPreviewed,
}: InstallFromSourceDialogProps) {
  const t = useTranslations("extensions.U1")
  const words = useSpecWords()
  const inputId = useId()
  const inputRef = useRef<HTMLInputElement>(null)
  const [input, setInput] = useState("")
  const [recognition, setRecognition] = useState<Recognition>({
    phase: "empty",
  })
  const [previewing, setPreviewing] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)
  // A preview that comes back after the dialog closed — or was taken off
  // the page without ever being told `open={false}` — is discarded.
  const openRef = useRef(open)
  useEffect(() => {
    openRef.current = open
    return () => {
      openRef.current = false
    }
  }, [open])

  // Recognize what was typed once typing pauses. Offline: the backend only
  // parses.
  const trimmed = input.trim()
  useEffect(() => {
    if (!open || trimmed === "") return
    let cancelled = false
    const timer = window.setTimeout(() => {
      setRecognition({ phase: "parsing", input: trimmed })
      parseSource(trimmed).then(
        (spec) => {
          if (!cancelled) {
            setRecognition({ phase: "recognized", input: trimmed, spec })
          }
        },
        (error: unknown) => {
          if (!cancelled) {
            setRecognition({
              phase: "invalid",
              input: trimmed,
              message: extMessageOf(error),
            })
          }
        }
      )
    }, PARSE_DEBOUNCE_MS)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [open, trimmed])

  if (!open) return null

  const current =
    trimmed === ""
      ? ({ phase: "empty" } as const)
      : recognition.phase !== "empty" && recognition.input === trimmed
        ? recognition
        : ({ phase: "parsing", input: trimmed } as const)

  const preview = async () => {
    if (previewing || trimmed === "") return
    setPreviewing(true)
    setPreviewError(null)
    try {
      const spec =
        current.phase === "recognized"
          ? current.spec
          : await parseSource(trimmed)
      const result = await stagePreview({ kind: "source", spec })
      if (result.kind !== "staged") return
      if (!openRef.current) {
        forgetPreviewOrigin(result.staged.previewId)
        void discardPreview(result.staged.previewId).catch(() => {})
        return
      }
      onPreviewed(result.staged)
      onOpenChange(false)
    } catch (error) {
      setPreviewError(extMessageOf(error))
    } finally {
      setPreviewing(false)
    }
  }

  const recognized = current.phase === "recognized" ? current.spec : null
  const described = recognized ? words(recognized) : null

  return (
    <McpDialogFrame
      title={t("install.title")}
      onRequestClose={() => onOpenChange(false)}
      initialFocus={() => inputRef.current}
      footer={
        <>
          <Button
            type="button"
            variant="outline"
            onClick={() => onOpenChange(false)}
          >
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            disabled={
              previewing || trimmed === "" || current.phase === "invalid"
            }
            onClick={() => void preview()}
          >
            {previewing && (
              <Loader2 aria-hidden="true" className="animate-spin" />
            )}
            {previewing ? t("install.previewing") : t("install.preview")}
          </Button>
        </>
      }
    >
      <form
        className="space-y-4"
        onSubmit={(event) => {
          event.preventDefault()
          void preview()
        }}
      >
        <div className="space-y-1.5">
          <Label htmlFor={inputId}>{t("install.sourceLabel")}</Label>
          <div className="flex min-w-0 items-center gap-2">
            <Input
              id={inputId}
              ref={inputRef}
              value={input}
              autoComplete="off"
              autoCorrect="off"
              spellCheck={false}
              placeholder={t("install.placeholder")}
              onChange={(event) => {
                setInput(event.target.value)
                setPreviewError(null)
              }}
              className="min-w-0 flex-1 font-mono text-sm"
            />
            {described && (
              <DiscoverMark tone="info" className="shrink-0">
                {described.kind}
              </DiscoverMark>
            )}
          </div>
          <div role="status" aria-live="polite" className="min-h-5 text-xs">
            {current.phase === "parsing" && (
              <span className="text-muted-foreground">
                {t("install.recognizing")}
              </span>
            )}
            {current.phase === "invalid" && (
              <span className="text-tone-danger">{current.message}</span>
            )}
            {described && (
              <span className="block space-y-0.5">
                <span className="block text-muted-foreground">
                  <MachineText>{described.detail}</MachineText>
                </span>
                {described.note && (
                  <span className="block text-muted-foreground">
                    {described.note}
                  </span>
                )}
              </span>
            )}
          </div>
          {recognized?.kind === "github" && (
            <GithubAccountHint host={recognized.host} />
          )}
        </div>

        {previewError && (
          <FailureNote>
            <p className="font-medium">{t("install.previewFailed")}</p>
            <p>{previewError}</p>
          </FailureNote>
        )}

        <div className="space-y-1.5 text-xs text-muted-foreground">
          <p className="font-medium text-foreground">
            {t("install.formats.title")}
          </p>
          <dl className="grid grid-cols-[6rem_minmax(0,1fr)] gap-x-3 gap-y-1">
            <dt>{t("install.kinds.npm")}</dt>
            <dd>{t("install.formats.npm")}</dd>
            <dt>{t("install.kinds.github")}</dt>
            <dd>{t("install.formats.github")}</dd>
            <dt>{t("install.kinds.dir")}</dt>
            <dd>{t("install.formats.dir")}</dd>
            <dt>{t("install.kinds.archive")}</dt>
            <dd>{t("install.formats.archive")}</dd>
          </dl>
        </div>
      </form>
    </McpDialogFrame>
  )
}
