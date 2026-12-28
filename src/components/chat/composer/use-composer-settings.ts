import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"

import { sourceOfKind } from "@/components/agents/source-picker"
import { useComposerOptions } from "@/components/chat/composer/composer-options"
import type { ComposerSource } from "@/components/chat/source-menu"
import { sameConfigOptions, sameModes } from "@/contexts/acp/session-selectors"
import type { UseConnectionReturn } from "@/hooks/use-connection"
import type { ConversationSettings } from "@/lib/agent-contract"
import {
  configOptionOffers,
  configOptionValue,
} from "@/lib/config-option-values"
import {
  expectedModes,
  expectedOptions,
  optionsWithPicks,
  settingValuesOf,
} from "@/lib/expected-settings"
import {
  getKnownAgentOptions,
  knownStartIn,
  rememberAgentOptions,
  subscribeKnownAgentOptions,
  type SettingValues,
} from "@/lib/known-agent-options"
import { getKnownConversationSettings } from "@/lib/known-conversation-settings"
import {
  getSavedPrefsForConnect,
  hasConnectSelection,
  saveConfigPreference,
  saveModePreference,
} from "@/lib/selector-prefs-storage"
import type { ComposerConfigOption } from "@/lib/session-settings"
import type {
  AgentType,
  SessionConfigOptionInfo,
  SessionModeStateInfo,
} from "@/lib/types"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  noteConversationSettings,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  dropHeldMode,
  dropHeldOption,
  dropHeldPicks,
  heldFor,
  holdMode,
  holdOption,
  useHeldPicksStore,
} from "@/stores/held-picks-store"

const NO_OPTIONS: SessionConfigOptionInfo[] = []

/** How long the agent's answer to a pick is waited for before the next one is
 *  set. Most answer at once; one that never says anything must not keep the
 *  rest. */
const PICK_ANSWER_MS = 5_000

export interface UseComposerSettingsOptions {
  /** The surface's connection key. */
  contextKey: string
  agentType: AgentType
  /** What it runs on. */
  composerSource: Pick<ComposerSource, "source" | "preview">
  /** The conversation's row; `null` for a draft. */
  conversationId: number | null
  /** The folder it works in; `null` for a chat without one. */
  folder: string | null
  /** The runtime session shown. */
  runtimeConversationId: number
  conn: UseConnectionReturn
  /** `conn` is another agent's or source's than the one selected. */
  connIsForOtherAgent: boolean
  /** The agent can run as it is. Of one that can't, only what is wrong is
   *  told: what it offered before is no use. */
  usable: boolean
  /** A session is on its way, which will say what the agent offers. */
  starting: boolean
  /** A draft's mode; a conversation's only when its backend can't record one
   *  for the next message. */
  modeId: string | null
  setModeId: (modeId: string | null) => void
  /** Whether a pick now is still a draft's, and so the default for new
   *  conversations. */
  isDraftForDefaults: () => boolean
  /** Sets one on the connection. Resolves to `false` when that is gone, and
   *  nobody took it. */
  setConfigOption: (
    configId: string,
    valueId: string,
    opts?: { saveAsDefault?: boolean }
  ) => Promise<boolean>
}

export interface ComposerSettings {
  modes: SessionModeStateInfo | null
  configOptions: ComposerConfigOption[]
  /** The models can't be listed until the agent is signed in. */
  modelsNeedSignIn: boolean
  selectedModeId: string | null
  /** What there is to set isn't known, and about to be. A value that isn't
   *  known yet is left blank instead. */
  loading: boolean
  /** Something was picked that the session is still to take: nothing is sent
   *  before it has. */
  holding: boolean
  changeOption: (configId: string, valueId: string) => void
  changeMode: (modeId: string) => void
}

/** `next`, or the value before it while the two are the same: an answer that
 *  changes nothing renders nothing. */
function useUnchanged<T>(next: T, same: (a: T, b: T) => boolean): T {
  const [kept, setKept] = useState(next)
  const unchanged = useMemo(
    () => kept === next || same(kept, next),
    [kept, next, same]
  )
  if (unchanged) return kept
  setKept(next)
  return next
}

function sameModesOrNone(
  a: SessionModeStateInfo | null,
  b: SessionModeStateInfo | null
): boolean {
  return b === null ? a === null : sameModes(a, b)
}

function valuesOf(settings: ConversationSettings): SettingValues {
  return { mode: settings.mode ?? null, options: settings.options ?? {} }
}

/**
 * The agent settings a composer shows and changes: what its session says, and
 * before that is up, or while it is away, what is known without it — the
 * lists the agent last offered on this source (`known-agent-options`), a
 * conversation's on what it last ran with, a draft's on what new ones begin
 * with. The session's answer then takes their place, which shows only where
 * it differs.
 *
 * They can be changed all the while. A pick no session can take yet is held
 * and shown, and set as soon as one can, before anything is sent.
 */
export function useComposerSettings({
  contextKey,
  agentType,
  composerSource,
  conversationId,
  folder,
  runtimeConversationId,
  conn,
  connIsForOtherAgent,
  usable,
  starting,
  modeId,
  setModeId,
  isDraftForDefaults,
  setConfigOption,
}: UseComposerSettingsOptions): ComposerSettings {
  const persisted = conversationId !== null
  const { source, preview } = composerSource
  const own = !connIsForOtherAgent && conn.agentType === agentType
  // A dropped connection's last word still is what the session is set to.
  const live = own && conn.selectorsReady
  const accepting =
    live && (conn.status === "connected" || conn.status === "prompting")

  // A draft that can't say yet what it will run on, as the sources aren't
  // read, most likely runs on what the last one did. A conversation is
  // on one source, so nothing stands in for that.
  const nameless = source === null && (persisted || preview !== null)
  const getKnown = useCallback(
    () =>
      usable && !nameless ? getKnownAgentOptions(agentType, source) : null,
    [agentType, nameless, source, usable]
  )
  const known = useSyncExternalStore(
    subscribeKnownAgentOptions,
    getKnown,
    getKnown
  )

  // What the conversation last ran with, read with its source; until then,
  // what it was when last open here.
  const row = useConversationSourceStore((s) =>
    conversationId === null ? undefined : s.sources[conversationId]
  )
  const lastHere = useMemo(
    () =>
      conversationId === null
        ? undefined
        : getKnownConversationSettings(conversationId),
    [conversationId]
  )
  const settings = row?.settings ?? lastHere
  const expected = useMemo(() => {
    if (live || known === null) return null
    if (persisted) {
      const values = settings ? valuesOf(settings) : null
      return {
        modes: expectedModes(known, values?.mode),
        options: expectedOptions(known, values),
      }
    }
    const start = knownStartIn(known, folder)
    const { configValues } = getSavedPrefsForConnect(agentType, contextKey)
    return {
      modes: expectedModes(known, modeId, start?.mode),
      options: expectedOptions(known, start, configValues ?? {}),
    }
  }, [agentType, contextKey, folder, known, live, modeId, persisted, settings])

  const anyHeld = useHeldPicksStore((s) => s.picks[contextKey])
  const held =
    anyHeld && heldFor(anyHeld, { agentType, source }) ? anyHeld : null

  // Seen for the first time, an agent's settings show as they come in.
  const said = own ? conn : null
  const modes = useUnchanged(
    (expected ? expected.modes : said?.modes) ?? null,
    sameModesOrNone
  )
  const saidOptions =
    (expected ? expected.options : said?.configOptions) ?? NO_OPTIONS
  const heldOptions = held?.options
  const options = useMemo(
    () =>
      heldOptions ? optionsWithPicks(saidOptions, heldOptions) : saidOptions,
    [heldOptions, saidOptions]
  )
  const published = useUnchanged(options, sameConfigOptions)
  const { configOptions, modelsNeedSignIn } = useComposerOptions({
    runtimeConversationId,
    connectionId: live ? conn.connectionId : null,
    published,
    turnOpen: conn.status === "prompting",
  })

  // A conversation follows the backend's record of the mode picked for its
  // next message; a draft its own pick (codeg#1179).
  const recordedMode = expected ? settings?.next_mode : conn.composerModeId
  const pickedMode = persisted
    ? (held?.mode ?? recordedMode ?? (connIsForOtherAgent ? null : modeId))
    : modeId
  const selectedModeId = useMemo(() => {
    if (!modes || modes.available_modes.length === 0) return null
    if (modes.available_modes.some((mode) => mode.id === pickedMode)) {
      return pickedMode
    }
    return modes.current_mode_id ?? modes.available_modes[0].id
  }, [modes, pickedMode])

  // ── Remembering what the session says ──

  // Which source this very connection runs on, by its own account: the one
  // picked may be ahead of it.
  const runsOn = useConversationRuntimeStore((s) =>
    conn.connectionId !== null &&
    s.byConversationId.get(runtimeConversationId)?.transcript?.connectionId ===
      conn.connectionId
      ? sourceOfKind(
          agentType,
          selectSessionView(s, runtimeConversationId)?.instance
        )
      : null
  )
  // Not the whole of what the agent offers.
  const partial = configOptions.some(
    (option) => option.lock === "models_loading" || option.lock === "sign_in"
  )
  const { modes: connModes, configOptions: connOptions } = conn
  const settled = accepting && held === null
  useEffect(() => {
    if (!settled || runsOn === null || partial) return
    rememberAgentOptions(
      agentType,
      runsOn,
      { modes: connModes?.available_modes ?? [], options: configOptions },
      // Not one that was opened with settings picked for it alone.
      !persisted && !hasConnectSelection(contextKey)
        ? { folder, values: settingValuesOf(connModes, connOptions) }
        : undefined
    )
  }, [
    agentType,
    configOptions,
    connModes,
    connOptions,
    contextKey,
    folder,
    partial,
    persisted,
    runsOn,
    settled,
  ])
  const composerModeId = conn.composerModeId ?? undefined
  useEffect(() => {
    // Each time the row is read too: that may have been before the backend
    // recorded these.
    if (!settled || conversationId === null || row === undefined) return
    const { mode, options } = settingValuesOf(connModes, connOptions)
    noteConversationSettings(conversationId, {
      mode: mode ?? undefined,
      next_mode: composerModeId,
      options: { ...options },
    })
  }, [composerModeId, connModes, connOptions, conversationId, row, settled])

  // ── Changing them ──

  const latest = useRef({ conn, accepting, held, source, modes })
  useEffect(() => {
    latest.current = { conn, accepting, held, source, modes }
  })
  // The last value picked for each, for a pick that comes back untaken after
  // a newer one was made.
  const picked = useRef(new Map<string, string>())
  const changeOption = useCallback(
    (configId: string, valueId: string) => {
      const now = latest.current
      // The first message is on its way: it runs with what was showing.
      if (now.conn.selectorsLocked) return
      picked.current.set(configId, valueId)
      const saveAsDefault = isDraftForDefaults()
      const hold = () => {
        if (picked.current.get(configId) !== valueId) return
        const of = { agentType, source: latest.current.source }
        holdOption(contextKey, of, configId, valueId)
      }
      // Behind the ones that wait, or it would be overtaken by them.
      if (now.accepting && now.held === null) {
        void setConfigOption(configId, valueId, { saveAsDefault }).then(
          (taken) => {
            if (!taken) hold()
          }
        )
        return
      }
      if (saveAsDefault) saveConfigPreference(agentType, configId, valueId)
      hold()
    },
    [agentType, contextKey, isDraftForDefaults, setConfigOption]
  )
  const changeMode = useCallback(
    (nextModeId: string) => {
      const now = latest.current
      if (now.conn.selectorsLocked) return
      if (isDraftForDefaults()) {
        // A draft's pick is the default for new conversations.
        setModeId(nextModeId)
        if (now.modes) {
          saveModePreference(agentType, {
            ...now.modes,
            current_mode_id: nextModeId,
          })
        }
        return
      }
      if (now.accepting && now.held === null) {
        // Recorded on its connection, and so on its row: the send applies it.
        now.conn.setComposerMode(nextModeId).catch((e: unknown) => {
          // An older server without that record: kept here, as before.
          console.error("[ComposerSettings] setComposerMode:", e)
          setModeId(nextModeId)
        })
        return
      }
      holdMode(contextKey, { agentType, source: now.source }, nextModeId)
    },
    [agentType, contextKey, isDraftForDefaults, setModeId]
  )

  // The held picks go to the session once it can take them, one by one in the
  // order they were made: the model decides which effort levels there are.
  const setting = useRef(false)
  // Counts them, to go on with the next: one picked again meanwhile changes
  // nothing here when the older pick of it is done.
  const [applied, setApplied] = useState(0)
  // Which levels those are comes with the agent's answer to the model, after
  // the call that set it has returned.
  const [waitedOut, setWaitedOut] = useState(0)
  const answerDue =
    applied !== waitedOut &&
    accepting &&
    held !== null &&
    conn.optionsUnanswered
  useEffect(() => {
    if (!answerDue) return
    const timer = setTimeout(() => setWaitedOut(applied), PICK_ANSWER_MS)
    return () => clearTimeout(timer)
  }, [answerDue, applied])
  useEffect(() => {
    if (!anyHeld || setting.current) return
    if (held === null) {
      dropHeldPicks(contextKey)
      return
    }
    if (!accepting || answerDue) return
    const settle = (done: Promise<boolean>, drop: () => void) => {
      setting.current = true
      void done.then((taken) => {
        setting.current = false
        // Not taken: the connection has just gone, so it waits for the next,
        // which may be up already.
        if (taken) drop()
        setApplied((count) => count + 1)
      })
    }
    const [next] = Object.entries(held.options)
    if (next) {
      const [id, value] = next
      const drop = () => dropHeldOption(contextKey, id, value)
      const option = connOptions?.find((candidate) => candidate.id === id)
      const lock = configOptions.find((candidate) => candidate.id === id)?.lock
      if (lock === "after_turn") return
      if (
        !option ||
        lock ||
        !configOptionOffers(option, value) ||
        configOptionValue(option) === value
      ) {
        drop()
        return
      }
      settle(setConfigOption(id, value), drop)
      return
    }
    const mode = held.mode
    if (mode === null) return
    settle(
      latest.current.conn.setComposerMode(mode).then(
        () => true,
        (e: unknown) => {
          console.error("[ComposerSettings] setComposerMode:", e)
          setModeId(mode)
          return true
        }
      ),
      () => dropHeldMode(contextKey, mode)
    )
  }, [
    accepting,
    answerDue,
    anyHeld,
    applied,
    configOptions,
    connOptions,
    contextKey,
    held,
    setConfigOption,
    setModeId,
  ])

  return {
    modes,
    configOptions,
    modelsNeedSignIn,
    selectedModeId,
    loading: !live && known === null && starting,
    // Until a session can take them, nothing is sent to it either; nor
    // during a turn, whose end some of them wait for.
    holding: held !== null && live && conn.status === "connected",
    changeOption,
    changeMode,
  }
}
