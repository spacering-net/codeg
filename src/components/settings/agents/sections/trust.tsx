"use client"

/**
 * The "Trust records" section of an agent's settings page (DESIGN §6): the
 * trust each of the kind's accounts saved in the CLI's own files, with a way
 * to revoke an entry. Codeg keeps no trust of its own, so the list is what
 * the CLI itself reads, and a revoked entry makes the CLI ask again.
 *
 * The page mounts this inside its own titled section. Revoking acts at once
 * (no page draft), and the phone shows the same list inline in the agent's
 * detail.
 */

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { Info, Loader2, ShieldCheck } from "lucide-react"

import { SettingCard, SettingNote } from "@/components/shared/setting-card"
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
  parseAgentInstanceId,
  parseTrustRecord,
  type AgentInstanceId,
  type ApprovalSubject,
  type InstanceSummary,
  type TrustRecord,
} from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { listTrustRecords, revokeTrustRecord } from "@/lib/api/agent-trust"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

/**
 * The kinds whose CLI keeps trust records of its own (DESIGN §6): Claude's
 * `hasTrustDialogAccepted` and MCP server answers, Codex's `trust_level` and
 * hook hashes, Pi's `trust.json`. With nothing saved they say the CLI will
 * ask; any other kind (an ACP agent) gets a one-line note instead. A kind
 * outside this set that does list records still shows them.
 */
const KINDS_WITH_NATIVE_TRUST: ReadonlySet<AgentType> = new Set<AgentType>([
  "claude_code",
  "codex",
  "pi",
])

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

/** One account's saved trust, or why it couldn't be read. */
interface AccountTrust {
  instance: InstanceSummary
  records: TrustRecord[]
  error?: string
}

/** What the last read found, tagged with the kind and attempt it was for. */
type Loaded =
  | { kind: AgentType; attempt: number; accounts: AccountTrust[] }
  | { kind: AgentType; attempt: number; error: string }

/** The record the confirmation is about. */
interface Revoking {
  instance: AgentInstanceId
  record: TrustRecord
  busy: boolean
  error: string | null
}

/** Identifies a record within one account's list. */
function recordKey(record: TrustRecord): string {
  return JSON.stringify([
    record.subject,
    record.path,
    record.detail ?? null,
    record.value,
  ])
}

/** The kind's accounts (the default one first) and each one's records. */
async function readTrust(kind: AgentType): Promise<AccountTrust[]> {
  const own = (await listAgentInstances()).flatMap((instance) => {
    const id = parseAgentInstanceId(instance.id)
    return id?.kind === kind ? [{ instance, added: id.slug !== null }] : []
  })
  // A stable sort: the added accounts keep the order they're listed in.
  own.sort((a, b) => Number(a.added) - Number(b.added))
  return Promise.all(
    own.map(async ({ instance }): Promise<AccountTrust> => {
      try {
        const listed = await listTrustRecords(instance.id)
        const records = listed.flatMap((value) => {
          const record = parseTrustRecord(value)
          return record ? [record] : []
        })
        return { instance, records }
      } catch (error) {
        return { instance, records: [], error: toErrorMessage(error) }
      }
    })
  )
}

function withoutRecord(
  loaded: Loaded,
  instance: AgentInstanceId,
  record: TrustRecord
): Loaded {
  if (!("accounts" in loaded)) return loaded
  const key = recordKey(record)
  return {
    ...loaded,
    accounts: loaded.accounts.map((account) =>
      account.instance.id === instance
        ? {
            ...account,
            records: account.records.filter((r) => recordKey(r) !== key),
          }
        : account
    ),
  }
}

export function AgentTrustSection({ kind }: { kind: AgentType }) {
  const t = useTranslations("WorkspaceTrust")
  const agent = getAgentLabel(kind)
  // Bumped by "Try again": the read it starts replaces the shown one.
  const [attempt, setAttempt] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [revoking, setRevoking] = useState<Revoking | null>(null)

  useEffect(() => {
    let current = true
    readTrust(kind).then(
      (accounts) => {
        if (current) setLoaded({ kind, attempt, accounts })
      },
      (error: unknown) => {
        if (current) setLoaded({ kind, attempt, error: toErrorMessage(error) })
      }
    )
    return () => {
      current = false
    }
  }, [kind, attempt])

  // A read made for another agent, or before "Try again", isn't this one's.
  const result =
    loaded && loaded.kind === kind && loaded.attempt === attempt ? loaded : null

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

  if ("error" in result) {
    return (
      <div className="space-y-2">
        <SettingsError>
          {t("records.loadFailed", { message: result.error })}
        </SettingsError>
        {retry}
      </div>
    )
  }

  const { accounts } = result
  const saved = accounts.some((account) => account.records.length > 0)
  const failed = accounts.some((account) => account.error !== undefined)

  if (!saved && !failed) {
    // The CLI asks on its own when it first needs trust; nothing here
    // stands between it and the folder.
    return KINDS_WITH_NATIVE_TRUST.has(kind) ? (
      <SettingNote icon={ShieldCheck}>
        {t("records.empty", { agent })}
      </SettingNote>
    ) : (
      <SettingNote icon={Info}>
        {t("records.noNativeStore", { agent })}
      </SettingNote>
    )
  }

  // One account needs no heading: the page already says whose section it is.
  const named = accounts.length > 1

  return (
    <div className="space-y-4">
      {accounts.map((account) => (
        <AccountRecords
          key={account.instance.id}
          account={account}
          named={named}
          retry={retry}
          onRevoke={(record) =>
            setRevoking({
              instance: account.instance.id,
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

function AccountRecords({
  account,
  named,
  retry,
  onRevoke,
}: {
  account: AccountTrust
  named: boolean
  retry: React.ReactNode
  onRevoke: (record: TrustRecord) => void
}) {
  const t = useTranslations("WorkspaceTrust")
  const { instance, records, error } = account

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
      <p className="text-xs leading-5 text-muted-foreground">
        {t("records.accountEmpty")}
      </p>
    )
  } else {
    body = (
      <SettingCard role="list" aria-label={instance.name}>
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

  return (
    <div className="space-y-2">
      {named ? (
        <h3 className="text-xs font-medium text-muted-foreground">
          {instance.name}
        </h3>
      ) : null}
      {body}
    </div>
  )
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
          {record.value ? (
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
