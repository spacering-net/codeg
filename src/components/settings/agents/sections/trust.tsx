"use client"

/**
 * The trust an agent's CLI saved in its own files, for each folder its
 * sources run in, with a way to revoke an entry. Codeg keeps no trust of its
 * own, so the list is what the CLI itself reads, and a revoked entry makes
 * the CLI ask again. Revoking acts at once.
 */

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2, ShieldCheck } from "lucide-react"

import {
  SettingCard,
  SettingGroup,
  SettingNote,
} from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  parseTrustRecord,
  type AgentInstanceId,
  type ApprovalSubject,
  type KindSources,
  type TrustRecord,
} from "@/lib/agent-contract"
import { listTrustRecords, revokeTrustRecord } from "@/lib/api/agent-trust"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { sourceLabelOf } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useSources } from "@/stores/sources-store"

/** The agents whose CLI keeps trust records of its own: Claude's
 *  `hasTrustDialogAccepted` and MCP server answers, Codex's `trust_level` and
 *  hook hashes, Pi's `trust.json`. */
const KINDS_WITH_TRUST: ReadonlySet<AgentType> = new Set<AgentType>([
  "claude_code",
  "codex",
  "pi",
])

export function hasTrustRecords(kind: AgentType): boolean {
  return KINDS_WITH_TRUST.has(kind)
}

// Literal message keys per subject — next-intl only resolves literal keys.
const SUBJECT_KEYS = {
  workspace_trust: "records.subjects.workspace_trust",
  hooks: "records.subjects.hooks",
  mcp_servers: "records.subjects.mcp_servers",
  external_imports: "records.subjects.external_imports",
  tool: "records.subjects.tool",
  plan: "records.subjects.plan",
  unknown: "records.subjects.unknown",
} as const satisfies Record<ApprovalSubject, string>

/** The saved trust of one source's folder, or why it couldn't be read. */
interface FolderTrust {
  id: AgentInstanceId
  records: TrustRecord[]
  error?: string
}

/** What the last read found, and what it was for. */
interface Loaded {
  ids: string
  attempt: number
  folders: FolderTrust[]
}

/** The record the confirmation is about. */
interface Revoking {
  instance: AgentInstanceId
  record: TrustRecord
  busy: boolean
  error: string | null
}

/** Identifies a record within one folder's list. */
function recordKey(record: TrustRecord): string {
  return JSON.stringify([
    record.subject,
    record.path,
    record.detail ?? null,
    record.value,
  ])
}

/** The agent's own folder, then those of the accounts that don't run in it. */
function foldersOf({ kind, sources }: KindSources): AgentInstanceId[] {
  const apart = sources.filter(
    ({ id, account_mode: mode }) =>
      id !== kind && mode !== undefined && mode !== "same_folder"
  )
  return [kind, ...apart.map(({ id }) => id)]
}

function readTrust(ids: AgentInstanceId[]): Promise<FolderTrust[]> {
  return Promise.all(
    ids.map(async (id): Promise<FolderTrust> => {
      try {
        const listed = await listTrustRecords(id)
        const records = listed.flatMap((value) => {
          const record = parseTrustRecord(value)
          return record ? [record] : []
        })
        return { id, records }
      } catch (error) {
        return { id, records: [], error: toErrorMessage(error) }
      }
    })
  )
}

function withoutRecord(
  loaded: Loaded,
  instance: AgentInstanceId,
  record: TrustRecord
): Loaded {
  const key = recordKey(record)
  return {
    ...loaded,
    folders: loaded.folders.map((folder) =>
      folder.id === instance
        ? {
            ...folder,
            records: folder.records.filter((r) => recordKey(r) !== key),
          }
        : folder
    ),
  }
}

export function AgentTrustSection({ kind }: { kind: AgentType }) {
  const t = useTranslations("WorkspaceTrust")
  const tLabel = useTranslations("Sources.label")
  const agent = getAgentLabel(kind)
  const { kinds, current, error } = useSources(kind)
  // The agent's own folder is there whether or not its sources are known.
  const read = kinds !== null || error !== null
  const ids = (current ? foldersOf(current) : read ? [kind] : []).join("\n")
  // Bumped by "Try again": the read it starts replaces the shown one.
  const [attempt, setAttempt] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [revoking, setRevoking] = useState<Revoking | null>(null)

  useEffect(() => {
    if (!ids) return
    let wanted = true
    void readTrust(ids.split("\n")).then((folders) => {
      if (wanted) setLoaded({ ids, attempt, folders })
    })
    return () => {
      wanted = false
    }
  }, [ids, attempt])

  // A read made for other folders, or before "Try again", isn't this one's.
  const result =
    loaded && loaded.ids === ids && loaded.attempt === attempt ? loaded : null

  const confirmRevoke = () => {
    if (!revoking || revoking.busy) return
    const { instance, record } = revoking
    setRevoking({ instance, record, busy: true, error: null })
    revokeTrustRecord(instance, record).then(
      () => {
        setLoaded((prev) => prev && withoutRecord(prev, instance, record))
        setRevoking(null)
      },
      (error: unknown) => {
        setRevoking({
          instance,
          record,
          busy: false,
          error: toErrorMessage(error),
        })
      }
    )
  }

  if (!result) {
    return (
      <p
        role="status"
        className="flex items-center gap-2 text-xs leading-5 text-muted-foreground"
      >
        <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
        {t("records.loading")}
      </p>
    )
  }

  const retry = (
    <Button
      type="button"
      variant="outline"
      size="xs"
      onClick={() => setAttempt((n) => n + 1)}
    >
      {t("records.retry")}
    </Button>
  )

  const { folders } = result
  if (folders.every(({ records, error }) => !records.length && !error)) {
    // The CLI asks on its own when it first needs trust; nothing here
    // stands between it and the folder.
    return (
      <SettingNote icon={ShieldCheck}>
        {t("records.empty", { agent })}
      </SettingNote>
    )
  }

  return (
    <div className="space-y-5">
      {folders.map((folder) => (
        <FolderRecords
          key={folder.id}
          folder={folder}
          name={sourceLabelOf(kinds, folder.id, tLabel)}
          // One needs no heading: the page already says whose it is.
          named={folders.length > 1}
          retry={retry}
          onRevoke={(record) =>
            setRevoking({
              instance: folder.id,
              record,
              busy: false,
              error: null,
            })
          }
        />
      ))}
      <RevokeDialog
        agent={agent}
        revoking={revoking}
        onCancel={() => {
          if (!revoking?.busy) setRevoking(null)
        }}
        onConfirm={confirmRevoke}
      />
    </div>
  )
}

function FolderRecords({
  folder,
  name,
  named,
  retry,
  onRevoke,
}: {
  folder: FolderTrust
  name: string
  named: boolean
  retry: React.ReactNode
  onRevoke: (record: TrustRecord) => void
}) {
  const t = useTranslations("WorkspaceTrust")
  const { records, error } = folder

  let body: React.ReactNode
  if (error !== undefined) {
    body = (
      <div className="space-y-2">
        <SettingsError>
          {t("records.accountLoadFailed", { message: error })}
        </SettingsError>
        {retry}
      </div>
    )
  } else if (records.length === 0) {
    body = (
      <p className="px-1 text-xs leading-5 text-muted-foreground">
        {t("records.accountEmpty")}
      </p>
    )
  } else {
    body = (
      <SettingCard role="list" aria-label={name}>
        {records.map((record) => (
          <RecordRow
            key={recordKey(record)}
            record={record}
            onRevoke={() => onRevoke(record)}
          />
        ))}
      </SettingCard>
    )
  }

  return named ? <SettingGroup title={name}>{body}</SettingGroup> : body
}

function RecordRow({
  record,
  onRevoke,
}: {
  record: TrustRecord
  onRevoke: () => void
}) {
  const t = useTranslations("WorkspaceTrust")
  const subject = t(SUBJECT_KEYS[record.subject])
  return (
    // Wraps rather than squeezing the path: on a narrow screen the button
    // drops under the text, still at the row's end.
    <div
      role="listitem"
      className="flex flex-wrap items-start justify-between gap-x-3 gap-y-2 p-3"
    >
      <div className="min-w-0 flex-[1_1_12rem] space-y-1">
        <p className="font-mono text-xs leading-5 break-all">{record.path}</p>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs leading-5 text-muted-foreground">
          <Badge variant="secondary">{subject}</Badge>
          {record.detail ? (
            <span className="min-w-0 break-all">{record.detail}</span>
          ) : null}
          {/* As the CLI stored it: `trusted`, a hook's hash, … */}
          {/* That it is trusted, its being listed says. */}
          {record.value && record.value !== "true" ? (
            <code
              className="max-w-full min-w-0 truncate font-mono"
              title={record.value}
            >
              {record.value}
            </code>
          ) : null}
        </div>
      </div>
      <Button
        type="button"
        variant="outline"
        size="xs"
        className="ms-auto"
        aria-label={t("records.revokeLabel", { path: record.path, subject })}
        onClick={onRevoke}
      >
        {t("records.revoke")}
      </Button>
    </div>
  )
}

function RevokeDialog({
  agent,
  revoking,
  onCancel,
  onConfirm,
}: {
  agent: string
  revoking: Revoking | null
  onCancel: () => void
  onConfirm: () => void
}) {
  const t = useTranslations("WorkspaceTrust")
  const busy = revoking?.busy ?? false
  return (
    <AlertDialog
      open={revoking !== null}
      onOpenChange={(open) => {
        if (!open) onCancel()
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("records.confirm.title")}</AlertDialogTitle>
          <AlertDialogDescription>
            {revoking
              ? t("records.confirm.description", {
                  agent,
                  path: revoking.record.path,
                })
              : null}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {revoking?.error ? (
          <SettingsError>
            {t("records.confirm.failed", { message: revoking.error })}
          </SettingsError>
        ) : null}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>
            {t("records.confirm.cancel")}
          </AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={busy}
            onClick={(event) => {
              // Stays open until the revoke lands, so a failure shows here.
              event.preventDefault()
              onConfirm()
            }}
          >
            {busy ? (
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
            ) : null}
            {t("records.confirm.confirm")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
