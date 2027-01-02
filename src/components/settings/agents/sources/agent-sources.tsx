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
import { useAgentReadiness } from "@/components/settings/agents/page/use-agent-readiness"
import {
  parseReadinessSnapshot,
  type AgentInstanceId,
  type FoundSource,
  type SourcePolicy,
  type SourceSummary,
} from "@/lib/agent-contract"
import { cancelAgentSignIn } from "@/lib/api/agent-auth"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import {
  addFoundSource,
  reorderSources,
  repairSourceSharing,
  saveSourceAsProvider,
  setSourcePolicy,
  signOutSource,
  updateSource,
  type SourcePatch,
} from "@/lib/api/sources"
import {
  toErrorMessage,
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource, sourceLabel } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useNow } from "@/lib/usage-limits/use-now"
import { refreshSources, useSources } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import { AddSourceDialog, type AddStart } from "./add-source-dialog"
import { ChangeKeyDialog } from "./change-key-dialog"
import { RemoveSourceDialog } from "./remove-source-dialog"
import { discardSourceTexts, SourceDetail } from "./source-detail"
import { mainModelOf } from "./source-models"
import { SourceRules } from "./source-rules"
import {
  inOrder,
  itemsOf,
  moved,
  ownBefore,
  takesOwnAlong,
  type OwnBefore,
  type SourceItem,
} from "./source-view"
import { SourceWays } from "./source-ways"
import { renderAgentSourcesLayout } from "./sources-layout"
import {
  AgentSourcesLayoutContext,
  useAgentSourcesLayoutOptions,
  type AgentSourcesLayoutOptions,
  type AgentSourcesParts,
  type OtherWay,
} from "./sources-parts"
import { UpgradeNotice } from "./upgrade-notice"
import { UseInTerminalDialog } from "./use-in-terminal-dialog"

export interface AgentSourcesProps extends AgentSourcesLayoutOptions {
  kind: AgentType
  /** The agent's own ways to connect it. */
  onOpenOther?: readonly OtherWay[]
  /** Goes to where the models of the agent's own settings are. */
  onOpenOwnModels?: () => void
}

/**
 * What an agent runs on: its sources in the order they are picked in, what
 * follows from that, adding one and everything about each. Every change
 * applies at once. Laid out by `renderLayout`: the desktop's by default, the
 * phone's from `AgentSourcesLayoutProvider`. Starts afresh for another agent.
 */
export function AgentSources({
  kind,
  focusSource,
  onFocusSource,
  renderLayout,
  ...rest
}: AgentSourcesProps) {
  const fromOwner = useAgentSourcesLayoutOptions()
  return (
    <SourcesHolder
      key={kind}
      kind={kind}
      {...rest}
      focusSource={
        focusSource !== undefined ? focusSource : fromOwner.focusSource
      }
      onFocusSource={onFocusSource ?? fromOwner.onFocusSource}
      renderLayout={renderLayout ?? fromOwner.renderLayout}
    />
  )
}

/** Lays out every `AgentSources` under it (props on one win). */
export function AgentSourcesLayoutProvider({
  value,
  children,
}: {
  value: AgentSourcesLayoutOptions
  children: ReactNode
}) {
  return (
    <AgentSourcesLayoutContext.Provider value={value}>
      {children}
    </AgentSourcesLayoutContext.Provider>
  )
}

/** One in a dialog, kept while that closes. */
interface Asked {
  item: SourceItem
  open: boolean
}

type Switches = Pick<SourceSummary, "auto_use" | "enabled">

const NO_WAYS: readonly OtherWay[] = []

function SourcesHolder({
  kind,
  focusSource,
  onFocusSource,
  renderLayout = renderAgentSourcesLayout,
  onOpenOther = NO_WAYS,
  onOpenOwnModels,
}: AgentSourcesProps) {
  const t = useTranslations("SourceSettings")
  const tLabel = useTranslations("Sources.label")
  const tRoot = useTranslations()
  const agent = getAgentLabel(kind)
  const { kinds, current: read, error: readError } = useSources(kind)
  const { snapshots, receive } = useAgentReadiness()
  const usage = useUsageLimitsStore((state) => state.snapshot)
  const now = useNow(60_000)
  // What is left of each is what this page is about: read while it is open.
  useEffect(() => useUsageLimitsStore.getState().watch(), [])

  const [busy, setBusy] = useState<ReadonlySet<AgentInstanceId>>(
    () => new Set()
  )
  // As just set, until that is saved and read again.
  const [switched, setSwitched] = useState<Record<AgentInstanceId, Switches>>(
    {}
  )
  const [order, setOrder] = useState<AgentInstanceId[] | null>(null)
  const [draftPolicy, setDraftPolicy] = useState<SourcePolicy | null>(null)
  const [ownSelected, setOwnSelected] = useState<AgentInstanceId | null>(null)
  const [adding, setAdding] = useState<{
    open: boolean
    start?: AddStart
    resume?: AgentInstanceId
  }>({ open: false })
  const [found, setFound] = useState<FoundSource["which"] | null>(null)
  const [signingIn, setSigningIn] = useState<Asked | null>(null)
  const [keyOf, setKeyOf] = useState<{
    id: AgentInstanceId
    open: boolean
  } | null>(null)
  const [removing, setRemoving] = useState<
    (Asked & { ownToo: boolean }) | null
  >(null)
  const [toTerminal, setToTerminal] = useState<
    (Asked & { own: OwnBefore | null }) | null
  >(null)

  const current = useMemo(() => {
    if (!read) return null
    const sources = read.sources.map((source) => ({
      ...source,
      ...switched[source.id],
    }))
    return { ...read, sources: order ? inOrder(sources, order) : sources }
  }, [read, order, switched])
  const items = useMemo(
    () =>
      current
        ? itemsOf(current, {
            snapshots,
            usage,
            now,
            label: (source) => sourceLabel(source, agent, tLabel),
          })
        : [],
    [current, snapshots, usage, now, agent, tLabel]
  )

  // What is picked next, and who has the most left, is the backend's to say,
  // and changes as the limits do.
  const standing = read
    ? items
        .map(({ source, status, report }) =>
          JSON.stringify([source.id, status, report?.state])
        )
        .sort()
        .join()
    : null
  const lastStanding = useRef(standing)
  useEffect(() => {
    const before = lastStanding.current
    lastStanding.current = standing
    if (before !== null && before !== standing) void refreshSources(kind)
  }, [kind, standing])

  const controlled = focusSource !== undefined
  const wanted = focusSource === undefined ? ownSelected : focusSource
  // The agent's own settings may be left out for the one that is the same.
  const selectedId =
    wanted && current ? (findSource([current], wanted)?.id ?? wanted) : wanted
  const selected = items.find(({ source }) => source.id === selectedId) ?? null
  const select = useCallback(
    (id: AgentInstanceId | null) => {
      if (!controlled) setOwnSelected(id)
      onFocusSource?.(id)
    },
    [controlled, onFocusSource]
  )

  /** Runs a request about one source, its controls waiting until the sources
   *  were read again. Resolves to whether it was done; a failure is a toast. */
  const run = useCallback(
    async (
      id: AgentInstanceId,
      request: () => Promise<unknown>,
      failed: string
    ): Promise<boolean> => {
      setBusy((held) => new Set(held).add(id))
      try {
        await request()
        return true
      } catch (failure) {
        toast.error(failed, {
          description: toLocalizedErrorMessage(
            failure,
            tRoot as unknown as AppErrorTranslator
          ),
        })
        return false
      } finally {
        await refreshSources(kind)
        setBusy((held) => {
          const next = new Set(held)
          next.delete(id)
          return next
        })
      }
    },
    [kind, tRoot]
  )

  const update = useCallback(
    async (id: AgentInstanceId, patch: SourcePatch) => {
      const shown: Switches = {}
      if (patch.autoUse !== undefined) shown.auto_use = patch.autoUse
      if (patch.enabled !== undefined) shown.enabled = patch.enabled
      setSwitched((held) => ({ ...held, [id]: shown }))
      const done = await run(
        id,
        () => updateSource(id, patch),
        t("toasts.saveFailed")
      )
      setSwitched((held) => {
        const next = { ...held }
        delete next[id]
        return next
      })
      return done
    },
    [run, t]
  )

  const held = useRef(snapshots)
  useEffect(() => {
    held.current = snapshots
  }, [snapshots])
  /** Finds out again whether it can be used. */
  const recheck = useCallback(
    async (id: AgentInstanceId) => {
      const shown = () =>
        held.current.find(({ instance }) => instance === id) ?? null
      const before = shown()
      const answer = await refreshAgentReadiness(id)
      // What was pushed meanwhile is newer than the answer.
      if (shown() !== before) return
      for (const value of answer) {
        const snapshot = parseReadinessSnapshot(value)
        if (snapshot) receive(snapshot)
      }
    },
    [receive]
  )

  const setAutoUse = useCallback(
    ({ source }: SourceItem, on: boolean) => {
      // A service with models of its own is only gone on with unasked once
      // it is said on which: the one it is used with.
      const model =
        on && source.provider && !source.fallback_model
          ? mainModelOf(kind, source.provider.model)
          : null
      void update(source.id, {
        autoUse: on,
        ...(model ? { fallbackModel: model } : {}),
      })
    },
    [kind, update]
  )

  const repair = useCallback(
    async (id: AgentInstanceId) => {
      const done = await run(
        id,
        async () => {
          await repairSourceSharing(id)
          await recheck(id)
        },
        t("toasts.repairFailed")
      )
      if (done) toast.success(t("toasts.repaired"))
    },
    [recheck, run, t]
  )

  const signIn = (id: AgentInstanceId) => {
    const item = items.find(({ source }) => source.id === id)
    if (item) setSigningIn({ item, open: true })
  }

  const signOut = (id: AgentInstanceId) =>
    run(
      id,
      async () => {
        await signOutSource(id)
        await recheck(id)
      },
      t("toasts.signOutFailed")
    )

  const saveAsProvider = async (id: AgentInstanceId) => {
    const done = await run(
      id,
      () => saveSourceAsProvider(kind),
      t("toasts.saveFailed")
    )
    if (done) toast.success(t("toasts.savedAsProvider"))
  }

  // One write after the other, or the last one made need not be the last one
  // stored.
  const writes = useRef<Promise<unknown>>(Promise.resolve())
  const write = useCallback(
    (request: () => Promise<unknown>, failed: string, settled: () => void) => {
      writes.current = writes.current
        .then(request)
        .catch((failure: unknown) => {
          toast.error(failed, { description: toErrorMessage(failure) })
        })
        .then(() => refreshSources(kind))
        .then(settled)
    },
    [kind]
  )

  // The order a drag reached, saved when it ends.
  const reached = useRef<AgentInstanceId[] | null>(null)
  const preview = useCallback((ids: AgentInstanceId[]) => {
    reached.current = ids
    setOrder(ids)
  }, [])
  const commit = useCallback(() => {
    const ids = reached.current
    reached.current = null
    if (!ids) return
    write(
      () => reorderSources(kind, ids),
      t("toasts.orderFailed"),
      // Not one that was dragged on meanwhile.
      () => setOrder((held) => (held === ids ? null : held))
    )
  }, [kind, t, write])
  const move = (id: AgentInstanceId, step: 1 | -1) => {
    preview(
      moved(
        items.map(({ source }) => source.id),
        id,
        step
      )
    )
    commit()
  }

  const setPolicy = (policy: SourcePolicy) => {
    setDraftPolicy(policy)
    write(
      () => setSourcePolicy(kind, policy),
      t("toasts.saveFailed"),
      () => setDraftPolicy((held) => (held === policy ? null : held))
    )
  }

  const openAdd = (start?: AddStart) => setAdding({ open: true, start })

  /** The one press the empty page takes, when something was found. */
  const addFound = async (which: FoundSource["which"]) => {
    setFound(which)
    try {
      await addFoundSource(kind, which)
      await refreshSources(kind)
      toast.success(t("add.ready"))
    } catch (failure) {
      toast.error(t("toasts.addFailed"), {
        description: toErrorMessage(failure),
      })
    } finally {
      setFound(null)
    }
  }

  const nameOf = (id: AgentInstanceId) => {
    const source = current && findSource([current], id)
    return source ? sourceLabel(source, agent, tLabel) : id
  }

  const authOf = (id: AgentInstanceId) =>
    snapshots.find(({ instance }) => instance === id)?.auth

  const detail =
    selected && current ? (
      <SourceDetail
        key={selected.source.id}
        item={selected}
        current={current}
        agent={agent}
        auth={authOf(selected.source.id)}
        busy={busy.has(selected.source.id)}
        onUpdate={(patch) => update(selected.source.id, patch)}
        onSignIn={() => signIn(selected.source.id)}
        onSignOut={() => void signOut(selected.source.id)}
        onRecheck={() =>
          void run(
            selected.source.id,
            () => recheck(selected.source.id),
            t("toasts.recheckFailed")
          )
        }
        onRepair={() => void repair(selected.source.id)}
        onRemove={() =>
          setRemoving({
            item: selected,
            ownToo: takesOwnAlong(current, selected.source),
            open: true,
          })
        }
        onSaveAsProvider={() => void saveAsProvider(selected.source.id)}
        onUseInTerminal={() =>
          setToTerminal({
            item: selected,
            own: ownBefore(current, items),
            open: true,
          })
        }
        others={onOpenOther}
        onOpenOwnModels={onOpenOwnModels}
      />
    ) : null

  const parts: AgentSourcesParts = {
    kind,
    agent,
    loading: kinds === null && !readError,
    error: readError && t("loadFailed", { error: readError }),
    current,
    items,
    selectedId,
    selected,
    select,
    add: () => openAdd(),
    actions: {
      setAutoUse,
      signIn,
      changeKey: (id) => setKeyOf({ id, open: true }),
      repair: (id) => void repair(id),
      recheck: (id) =>
        void run(id, () => recheck(id), t("toasts.recheckFailed")),
      resumeSignIn: (id) => setAdding({ open: true, resume: id }),
      cancelSignIn: ({ id, flow }) =>
        void run(
          id,
          () => cancelAgentSignIn(id, flow),
          t("toasts.cancelSignInFailed")
        ),
    },
    busy,
    order: { preview, commit, move },
    // It speaks of what was carried over; nothing of that is left without any.
    notice: items.length > 0 ? <UpgradeNotice kind={kind} /> : null,
    start: current ? (
      <SourceWays
        current={current}
        agent={agent}
        adding={found}
        onFound={(which) => void addFound(which)}
        onWay={openAdd}
        others={onOpenOther}
      />
    ) : null,
    rules: current ? (
      <SourceRules
        current={current}
        items={items}
        policy={draftPolicy ?? current.policy}
        onChange={setPolicy}
      />
    ) : null,
    detail,
    dialogs: (
      <>
        <AddSourceDialog
          kind={kind}
          open={adding.open}
          start={adding.start}
          resume={adding.resume}
          onOpenChange={(open) => setAdding((held) => ({ ...held, open }))}
          onOpenOther={onOpenOther}
        />
        {signingIn ? (
          <AgentSignInDialog
            instance={signingIn.item.source.id}
            name={signingIn.item.name}
            open={signingIn.open}
            onOpenChange={(open) => {
              setSigningIn({ ...signingIn, open })
              if (open) return
              // The account may be another one now. The backend looks at it
              // again by itself once the sign-in is over.
              void refreshSources(kind)
            }}
          />
        ) : null}
        {keyOf ? (
          <ChangeKeyDialog
            {...keyOf}
            onOpenChange={(open) => setKeyOf({ ...keyOf, open })}
            onSaved={() => {
              recheck(keyOf.id).catch(() => {})
              void refreshSources(kind)
            }}
          />
        ) : null}
        <RemoveSourceDialog
          item={removing?.item ?? null}
          agent={agent}
          ownToo={removing?.ownToo ?? false}
          nameOf={nameOf}
          open={removing?.open ?? false}
          onOpenChange={(open) =>
            setRemoving((held) => (held ? { ...held, open } : held))
          }
          onRemoved={(id) => {
            discardSourceTexts(kind, id)
            if (selectedId === id) select(null)
            void refreshSources(kind)
            if (removing) {
              toast.success(t("remove.done", { name: removing.item.name }))
            }
          }}
        />
        <UseInTerminalDialog
          item={toTerminal?.item ?? null}
          agent={agent}
          own={toTerminal?.own ?? null}
          open={toTerminal?.open ?? false}
          onOpenChange={(open) =>
            setToTerminal((held) => (held ? { ...held, open } : held))
          }
        />
      </>
    ),
  }

  return <Layout parts={parts} render={renderLayout} />
}

/** A component of its own, so that what `render` returns sits under the
 *  section as one element. */
function Layout({
  parts,
  render,
}: {
  parts: AgentSourcesParts
  render: (parts: AgentSourcesParts) => ReactNode
}): ReactNode {
  return render(parts)
}
