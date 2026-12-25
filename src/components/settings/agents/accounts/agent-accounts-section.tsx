"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentSignInDialog } from "@/components/agents/sign-in"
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
import type {
  AccountMode,
  AgentInstanceId,
  InstanceSummary,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  createAgentInstance,
  deleteAgentInstance,
  getAgentAccountModes,
  getAutoSwitchOnLimit,
  listAgentInstances,
  repairAgentInstanceSharing,
  setAgentBackupOrder,
  setAutoSwitchOnLimit,
  updateAgentInstance,
  type CreateAgentInstanceInput,
  type UpdateAgentInstanceInput,
} from "@/lib/api/agent-instances"
import {
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
} from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

import { AccountDetail } from "./account-detail"
import {
  ACCOUNTS_ORDER_KEY,
  accountItems,
  answerOrder,
  counts,
  freshSnapshots,
  instancesOfKind,
  isLive,
  mergeInstances,
  nextTicket,
  reorderBackups,
  withInstance,
  withSnapshots,
} from "./account-model"
import { AddAccountDialog } from "./add-account-dialog"
import { renderAgentAccountsLayout } from "./accounts-layout"
import {
  AgentAccountsLayout,
  AgentAccountsLayoutContext,
  useAgentAccountsLayoutOptions,
  type AgentAccountsLayoutOptions,
} from "./accounts-parts"

export interface AgentAccountsSectionProps extends AgentAccountsLayoutOptions {
  kind: AgentType
}

/**
 * The agent page's Accounts section (DESIGN §5, §5A, §5C): the kind's
 * accounts with their sign-in state, adding one, editing, backups for
 * usage limits and deleting. Every action applies at once; nothing here is
 * part of the page's draft. Laid out by `renderLayout` — the desktop's by
 * default, the phone's from `AgentAccountsLayoutProvider` — and remounted
 * from scratch for another kind.
 */
export function AgentAccountsSection({
  kind,
  selectedInstance,
  onSelectInstance,
  renderLayout,
}: AgentAccountsSectionProps) {
  const fromOwner = useAgentAccountsLayoutOptions()
  return (
    <AccountsHolder
      key={kind}
      kind={kind}
      selectedInstance={
        selectedInstance !== undefined
          ? selectedInstance
          : fromOwner.selectedInstance
      }
      onSelectInstance={onSelectInstance ?? fromOwner.onSelectInstance}
      renderLayout={renderLayout ?? fromOwner.renderLayout}
    />
  )
}

/** Lays out every `AgentAccountsSection` under it (props on a section win). */
export function AgentAccountsLayoutProvider({
  value,
  children,
}: {
  value: AgentAccountsLayoutOptions
  children: ReactNode
}) {
  return (
    <AgentAccountsLayoutContext.Provider value={value}>
      {children}
    </AgentAccountsLayoutContext.Provider>
  )
}

interface SignInState {
  id: AgentInstanceId
  open: boolean
}

type Snapshots = ReadonlyMap<AgentInstanceId, ReadinessSnapshot>
type AccountIds = ReadonlySet<AgentInstanceId>

function AccountsHolder({
  kind,
  selectedInstance,
  onSelectInstance,
  renderLayout = renderAgentAccountsLayout,
}: AgentAccountsSectionProps) {
  const t = useTranslations("AgentAccounts")
  const agent = getAgentLabel(kind)
  const controlled = selectedInstance !== undefined

  // The kind's instances, deleted ones included (their ids stay taken), in
  // their stored (Accounts / backup) order.
  const [instances, setInstances] = useState<InstanceSummary[]>([])
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [modes, setModes] = useState<AccountMode[] | null>(null)
  const [modesError, setModesError] = useState<string | null>(null)
  const [readiness, setReadiness] = useState<Snapshots>(() => new Map())
  const [autoSwitch, setAutoSwitch] = useState<boolean | null>(null)
  const [autoSwitchBusy, setAutoSwitchBusy] = useState(false)
  const [busy, setBusy] = useState<AccountIds>(() => new Set())
  const [ownSelected, setOwnSelected] = useState<AgentInstanceId | null>(null)
  const [adding, setAdding] = useState(false)
  const [signIn, setSignIn] = useState<SignInState | null>(null)
  const [deleteId, setDeleteId] = useState<AgentInstanceId | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [deleteError, setDeleteError] = useState<string | null>(null)
  const [orderBusy, setOrderBusy] = useState(false)
  // The order a drag reached, saved when it ends.
  const pendingOrder = useRef<AgentInstanceId[] | null>(null)
  // Replies come back in any order: these keep an older one from replacing
  // a newer reply or push, per account (`AnswerOrder`).
  const instanceAnswers = useRef(answerOrder())
  const readinessAnswers = useRef(answerOrder())
  // No reply changes anything once the section is gone.
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  /** A fetched list, but no account or order something newer has set. */
  const applyList = useCallback(
    (ticket: number, list: readonly InstanceSummary[]) => {
      const answers = instanceAnswers.current
      const fetched = instancesOfKind(list, kind)
      const takeOrder = counts(answers, ACCOUNTS_ORDER_KEY, ticket)
      const take = new Set(
        fetched
          .filter((instance) => counts(answers, instance.id, ticket))
          .map((instance) => instance.id)
      )
      setInstances((held) => mergeInstances(held, fetched, takeOrder, take))
    },
    [kind]
  )

  /** Fetched or pushed snapshots, but none older than one already shown. */
  const applySnapshots = useCallback(
    (ticket: number, snapshots: readonly unknown[]) => {
      const answers = readinessAnswers.current
      const fresh = freshSnapshots(answers, ticket, snapshots, kind)
      setReadiness((held) => withSnapshots(held, fresh))
    },
    [kind]
  )

  useEffect(() => {
    let live = true
    const listed = nextTicket(instanceAnswers.current)
    listAgentInstances({ includeRemoved: true }).then(
      (list) => {
        if (!live) return
        applyList(listed, list)
        setLoading(false)
      },
      (error: unknown) => {
        if (!live) return
        setLoadError(toErrorMessage(error))
        setLoading(false)
      }
    )
    getAgentAccountModes(kind).then(
      (list) => {
        if (live) setModes(list)
      },
      (error: unknown) => {
        if (!live) return
        setModes([])
        setModesError(toErrorMessage(error))
      }
    )
    // Unread, the switch stays disabled.
    getAutoSwitchOnLimit().then(
      (on) => {
        if (live) setAutoSwitch(on)
      },
      () => {}
    )
    // Without readiness the rows just don't say how their accounts are. A
    // push that arrives first wins over the list, which may be older.
    const ticket = nextTicket(readinessAnswers.current)
    listAgentReadiness().then(
      (list) => {
        if (live) applySnapshots(ticket, list)
      },
      () => {}
    )
    const unsubscribe = subscribeAgentReadiness((snapshot) => {
      if (live) applySnapshots(nextTicket(readinessAnswers.current), [snapshot])
    })
    return () => {
      live = false
      unsubscribe()
    }
  }, [applyList, applySnapshots, kind])

  const reload = useCallback(() => {
    const ticket = nextTicket(instanceAnswers.current)
    listAgentInstances({ includeRemoved: true }).then(
      (list) => {
        if (mounted.current) applyList(ticket, list)
      },
      () => {}
    )
  }, [applyList])

  /** Checks an account's readiness again (after a sign-in, a repair, an
   *  add); a failure leaves the row as it was. */
  const redetect = useCallback(
    (id: AgentInstanceId) => {
      const ticket = nextTicket(readinessAnswers.current)
      refreshAgentReadiness(id).then(
        (list) => {
          if (mounted.current) applySnapshots(ticket, list)
        },
        () => {}
      )
    },
    [applySnapshots]
  )

  const items = useMemo(
    () => accountItems(kind, instances, readiness),
    [kind, instances, readiness]
  )
  const backupItems = useMemo(() => {
    const byId = new Map(items.map((item) => [item.id, item]))
    return instances.flatMap((instance) => {
      const item = byId.get(instance.id)
      return item && item.useAsBackup ? [item] : []
    })
  }, [instances, items])
  const usedIds = useMemo(
    () => new Set(instances.map((instance) => instance.id)),
    [instances]
  )

  const selectedId =
    selectedInstance === undefined ? ownSelected : selectedInstance
  const selected = items.find((item) => item.id === selectedId) ?? null
  const select = useCallback(
    (id: AgentInstanceId | null) => {
      if (!controlled) setOwnSelected(id)
      onSelectInstance?.(id)
    },
    [controlled, onSelectInstance]
  )

  /** Runs a request for one account, its controls waiting meanwhile; a
   *  failure is a toast and resolves to `null`. */
  const forAccount = useCallback(
    async <T,>(
      id: AgentInstanceId,
      request: () => Promise<T>,
      failed: string
    ): Promise<T | null> => {
      setBusy((held) => new Set(held).add(id))
      try {
        return await request()
      } catch (error) {
        toast.error(failed, { description: toErrorMessage(error) })
        return null
      } finally {
        if (mounted.current) {
          setBusy((held) => {
            const next = new Set(held)
            next.delete(id)
            return next
          })
        }
      }
    },
    []
  )

  const update = useCallback(
    async (id: AgentInstanceId, patch: UpdateAgentInstanceInput) => {
      const ticket = nextTicket(instanceAnswers.current)
      const saved = await forAccount(
        id,
        () => updateAgentInstance(id, patch),
        t("toasts.saveFailed")
      )
      if (!saved || !mounted.current) return saved
      if (counts(instanceAnswers.current, id, ticket)) {
        setInstances((held) => withInstance(held, saved))
      }
      return saved
    },
    [forAccount, t]
  )

  const repair = useCallback(
    async (id: AgentInstanceId) => {
      const done = await forAccount(
        id,
        () => repairAgentInstanceSharing(id).then(() => true),
        t("toasts.repairFailed")
      )
      if (!done || !mounted.current) return
      toast.success(t("toasts.repaired"))
      redetect(id)
    },
    [forAccount, redetect, t]
  )

  const openSignIn = useCallback((id: AgentInstanceId) => {
    setSignIn({ id, open: true })
  }, [])

  const closeSignIn = useCallback(() => {
    // Kept until the next one, so the dialog can animate out.
    setSignIn((held) => (held ? { ...held, open: false } : held))
    if (signIn) redetect(signIn.id)
  }, [redetect, signIn])

  const create = useCallback(
    async (input: CreateAgentInstanceInput, signInAfter: boolean) => {
      const ticket = nextTicket(instanceAnswers.current)
      const created = await createAgentInstance(input)
      if (!mounted.current) return
      // A list fetched since may hold it already, maybe as changed since.
      if (counts(instanceAnswers.current, created.id, ticket)) {
        setInstances((held) => withInstance(held, created))
      }
      setAdding(false)
      toast.success(t("toasts.added", { name: created.name }))
      redetect(created.id)
      if (signInAfter) setSignIn({ id: created.id, open: true })
    },
    [redetect, t]
  )

  const askDelete = useCallback((id: AgentInstanceId) => {
    setDeleteError(null)
    setDeleteId(id)
  }, [])

  const confirmDelete = useCallback(() => {
    if (deleteId === null) return
    const id = deleteId
    const ticket = nextTicket(instanceAnswers.current)
    setDeleting(true)
    setDeleteError(null)
    deleteAgentInstance(id).then(
      () => {
        if (!mounted.current) return
        // Whatever a list fetched meanwhile says: deleted is final. Kept as
        // a tombstone, as the backend does; its id is never used again.
        counts(instanceAnswers.current, id, ticket)
        const removedAt = new Date().toISOString()
        setInstances((held) =>
          held.map((instance) =>
            instance.id === id
              ? {
                  ...instance,
                  removed_at: removedAt,
                  enabled: false,
                  use_as_backup: false,
                }
              : instance
          )
        )
        setDeleting(false)
        setDeleteId(null)
        if (selectedId === id) select(null)
        toast.success(t("toasts.deleted"))
      },
      (error: unknown) => {
        if (!mounted.current) return
        // Shown in the dialog: a refusal ("delete the accounts sharing it
        // first") is the user's to act on.
        setDeleting(false)
        setDeleteError(toErrorMessage(error))
      }
    )
  }, [deleteId, select, selectedId, t])

  const setAutoSwitchOn = useCallback(
    (on: boolean) => {
      setAutoSwitch(on)
      setAutoSwitchBusy(true)
      setAutoSwitchOnLimit(on).then(
        () => {
          if (mounted.current) setAutoSwitchBusy(false)
        },
        (error: unknown) => {
          toast.error(t("toasts.saveFailed"), {
            description: toErrorMessage(error),
          })
          if (!mounted.current) return
          setAutoSwitchBusy(false)
          setAutoSwitch(!on)
        }
      )
    },
    [t]
  )

  const previewBackups = useCallback(
    (next: AgentInstanceId[]) => {
      const reordered = reorderBackups(instances, next)
      // Newer than any list on its way.
      const answers = instanceAnswers.current
      counts(answers, ACCOUNTS_ORDER_KEY, nextTicket(answers))
      setInstances(reordered)
      pendingOrder.current = reordered
        .filter(isLive)
        .map((instance) => instance.id)
    },
    [instances]
  )

  const commitBackups = useCallback(() => {
    const ids = pendingOrder.current
    pendingOrder.current = null
    if (!ids || orderBusy) return
    setOrderBusy(true)
    setAgentBackupOrder(kind, ids).then(
      () => {
        if (mounted.current) setOrderBusy(false)
      },
      (error: unknown) => {
        toast.error(t("toasts.orderFailed"), {
          description: toErrorMessage(error),
        })
        if (!mounted.current) return
        setOrderBusy(false)
        reload()
      }
    )
  }, [kind, orderBusy, reload, t])

  const detail = selected ? (
    <AccountDetail
      key={selected.id}
      item={selected}
      agent={agent}
      busy={busy.has(selected.id)}
      onUpdate={(patch) => update(selected.id, patch)}
      onSignIn={() => openSignIn(selected.id)}
      onRepair={() => repair(selected.id)}
      onDelete={() => askDelete(selected.id)}
    />
  ) : null

  const deleteTarget = items.find((item) => item.id === deleteId)

  let error: string | null = null
  if (loadError) error = t("loadFailed", { error: loadError })
  else if (modesError) error = t("modesFailed", { error: modesError })

  const dialogs = (
    <>
      <AddAccountDialog
        open={adding}
        onOpenChange={setAdding}
        kind={kind}
        agent={agent}
        modes={modes ?? []}
        accounts={items}
        usedIds={usedIds}
        onCreate={create}
      />
      {signIn ? (
        <AgentSignInDialog
          instance={signIn.id}
          open={signIn.open}
          onOpenChange={(open) => {
            if (!open) closeSignIn()
          }}
        />
      ) : null}
      <AlertDialog
        open={deleteId !== null}
        onOpenChange={(open) => {
          if (!open && !deleting) setDeleteId(null)
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("delete.title", { name: deleteTarget?.name ?? "" })}
            </AlertDialogTitle>
            <AlertDialogDescription>{t("delete.body")}</AlertDialogDescription>
          </AlertDialogHeader>
          {deleteError ? (
            <p role="alert" className="text-sm break-words text-destructive">
              {deleteError}
            </p>
          ) : null}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={deleting}>
              {t("actions.cancel")}
            </AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={deleting}
              onClick={(event) => {
                // Stays open until the delete has gone through.
                event.preventDefault()
                confirmDelete()
              }}
            >
              {t("delete.confirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )

  return (
    <AgentAccountsLayout
      render={renderLayout}
      parts={{
        kind,
        agent,
        loading,
        error,
        accounts: items,
        selectedId,
        selected,
        select,
        addAccount: () => setAdding(true),
        canAddAccount: !loading && !loadError && (modes?.length ?? 0) > 0,
        signIn: openSignIn,
        repair,
        busy,
        detail,
        autoSwitch: {
          on: autoSwitch,
          busy: autoSwitchBusy,
          set: setAutoSwitchOn,
        },
        backups: {
          items: backupItems,
          preview: previewBackups,
          commit: commitBackups,
          busy: orderBusy,
        },
        dialogs,
      }}
    />
  )
}
