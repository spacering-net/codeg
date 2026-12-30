import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { sourceOfKind } from "@/components/agents/source-picker"
import { useAgentOptions } from "@/components/automations/use-agent-options"
import { useComposerOptions } from "@/components/chat/composer/composer-options"
import type { ComposerSource } from "@/components/chat/source-menu"
import { useConversationAgents } from "@/components/chat/source-menu/use-conversation-agents"
import type { PickTaken } from "@/contexts/acp/actions-context"
import { sameConfigOptions, sameModes } from "@/contexts/acp/session-selectors"
import type { UseConnectionReturn } from "@/hooks/use-connection"
import { rememberAdvertisedCommands } from "@/lib/advertised-commands-store"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type ConversationSettings,
} from "@/lib/agent-contract"
import { expectedAtPick } from "@/lib/agent-pick-settings"
import { toErrorMessage } from "@/lib/app-error"
import {
  configOptionOffers,
  configOptionValue,
} from "@/lib/config-option-values"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  expectedModes,
  expectedOptions,
  isModeOption,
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
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"
import {
  getSavedPrefsForConnect,
  hasConnectSelection,
  saveConfigPreference,
  saveModePreference,
} from "@/lib/selector-prefs-storage"
import type { ComposerConfigOption } from "@/lib/session-settings"
import { whyNotSwitched } from "@/lib/source-error"
import type {
  AgentType,
  PromptCapabilitiesInfo,
  SessionConfigOptionInfo,
  SessionModeStateInfo,
} from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  addDefaultsToPick,
  noteConversationSettings,
  useConversationSourceStore,
  type AgentPickChange,
} from "@/stores/conversation-source-store"
import {
  claimHeldPicks,
  dropHeldMode,
  dropHeldOption,
  dropHeldPicks,
  heldFor,
  heldPicksKey,
  holdMode,
  holdOption,
  moveHeldPicks,
  releaseHeldPicks,
  useHeldPicksStore,
} from "@/stores/held-picks-store"

const NO_OPTIONS: SessionConfigOptionInfo[] = []
const TEXT_ONLY: PromptCapabilitiesInfo = {
  image: false,
  audio: false,
  embedded_context: false,
}

/** How long the agent's answer to a pick is waited for before the next one is
 *  set. Most answer at once; one that never says anything must not keep the
 *  rest. */
const PICK_ANSWER_MS = 5_000

/** How long a pick waits that came as another turn began, until that shows
 *  here. */
const PICK_AGAIN_MS = 500

export interface UseComposerSettingsOptions {
  /** The surface's connection key. */
  contextKey: string
  /** The agent the next message goes to. */
  agentType: AgentType
  /** What it runs on. */
  composerSource: Pick<ComposerSource, "source" | "preview">
  /** The conversation's row; `null` for a draft. */
  conversationId: number | null
  /** The folder it works in; `null` for a chat without one. */
  folder: string | null
  /** The same, or the directory of a chat. */
  workingDir: string | null | undefined
  /** The runtime session shown. */
  runtimeConversationId: number
  conn: UseConnectionReturn
  /** A turn is at work in it. Not one that stopped on what it ran on, though
   *  that is still open: its agent is done with it, and takes changes. */
  turnRuns: boolean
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
  /** Sets one on the connection. Resolves to whether that was taken. */
  setConfigOption: (
    configId: string,
    valueId: string,
    opts?: { saveAsDefault?: boolean }
  ) => Promise<PickTaken>
}

export interface ComposerSettings {
  modes: SessionModeStateInfo | null
  configOptions: ComposerConfigOption[]
  /** The models can't be listed until the agent is signed in. */
  modelsNeedSignIn: boolean
  selectedModeId: string | null
  /** What the agent takes in a message: only text while nobody can say. */
  promptCapabilities: PromptCapabilitiesInfo
  /** Takes a press of send while the agent picked is still to say that; absent
   *  otherwise. `send` runs once by itself when it is known. */
  onAttachmentsHeld: ((send: () => void) => void) | undefined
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

/** An option's new value as part of what the picked agent starts with. */
function pickChangeOf(
  option: SessionConfigOptionInfo,
  value: string
): AgentPickChange {
  if (option.id === MODEL_CONFIG_OPTION_ID) return { model: value }
  if (isModeOption(option)) return { mode: value }
  return { options: { [option.id]: value } }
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
 * and shown, and set as soon as one can, before anything is sent: once it is
 * up, or, for an agent that takes a change between turns only, once the turn
 * is over.
 *
 * Another agent picked for a conversation's next message has no session before
 * that message: shown is what it will begin with, and a change is part of that
 * pick.
 */
export function useComposerSettings({
  contextKey,
  agentType,
  composerSource,
  conversationId,
  folder,
  workingDir,
  runtimeConversationId,
  conn,
  turnRuns,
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
  const agents = useConversationAgents(conversationId, agentType)
  const atPick =
    !live && agents.pending?.agent === agentType ? agents.pending : null

  // A draft that can't say yet what it will run on, as the sources aren't
  // read, most likely runs on what the last one did, and so does an agent just
  // picked. A conversation is on one source, so nothing stands in for that.
  const nameless =
    source === null && ((persisted && atPick === null) || preview !== null)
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
  // One picked that was never seen here is asked what it offers, apart from the
  // conversation. That is what a new conversation of it begins with, too.
  const asks = atPick !== null && usable && source !== null && known === null
  const asked = useAgentOptions(
    agentType,
    folder,
    asks,
    null,
    undefined,
    source,
    true
  )
  const answer = asks && asked.current ? asked.snapshot : null
  useEffect(() => {
    if (answer === null || source === null) return
    const { modes, config_options: options, available_commands } = answer
    rememberAgentOptions(
      agentType,
      source,
      {
        modes: modes?.available_modes ?? [],
        options,
        prompt: answer.prompt_capabilities,
      },
      { folder, values: settingValuesOf(modes, options) }
    )
    // None may only mean that they didn't come in time.
    if (available_commands.length > 0) {
      rememberAdvertisedCommands(agentType, workingDir, available_commands)
    }
  }, [agentType, answer, folder, source, workingDir])
  // What it takes in a message is only known then, too: a press of send that
  // came before waits for it.
  const untold =
    atPick !== null && usable && known === null && asked.error === null
  const pressed = useRef<{
    agentType: AgentType
    source: AgentInstanceId | null
    send: () => void
  } | null>(null)
  const sendOnceTold = useCallback(
    (send: () => void) => {
      pressed.current = { agentType, source, send }
    },
    [agentType, source]
  )
  useEffect(() => {
    const press = pressed.current
    if (!press) return
    // Its source may only turn out after the press.
    press.source ??= source
    const same =
      press.agentType === agentType &&
      (source === null || press.source === source)
    if (same && untold) return
    pressed.current = null
    // For another agent or source by now, the user presses it again.
    if (same) press.send()
  }, [agentType, source, untold])
  // The pick made before it was known what the agent offers. Once it is, by
  // this answer or by another conversation's, the user's defaults follow it.
  const undescribed = useRef<string | null>(null)
  const pickKey =
    atPick === null || source === null ? null : `${conversationId} ${source}`
  useEffect(() => {
    if (asks || pickKey === null) {
      undescribed.current = pickKey
      return
    }
    if (known === null || undescribed.current !== pickKey) return
    undescribed.current = null
    if (conversationId === null || source === null) return
    void addDefaultsToPick(conversationId, source)
  }, [asks, conversationId, known, pickKey, source])

  // What the conversation last ran with, read with its source; until then,
  // what it was when last open here.
  const row = useConversationSourceStore((s) =>
    conversationId === null ? undefined : s.sources[conversationId]
  )
  const lastHere = useMemo(
    () =>
      conversationId === null
        ? undefined
        : getKnownConversationSettings(conversationId, agentType),
    [agentType, conversationId]
  )
  const ofRow =
    row && parseAgentInstanceId(row.instance)?.kind === agentType
      ? row.settings
      : undefined
  const settings = ofRow ?? lastHere
  const expected = useMemo(() => {
    if (live || known === null) return null
    if (atPick) return expectedAtPick(known, atPick, folder, lastHere)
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
  }, [
    agentType,
    atPick,
    contextKey,
    folder,
    known,
    lastHere,
    live,
    modeId,
    persisted,
    settings,
  ])

  const picksKey = heldPicksKey(contextKey, conversationId)
  // Before anything else sees the conversation without them.
  useLayoutEffect(
    () => moveHeldPicks(contextKey, picksKey),
    [contextKey, picksKey]
  )
  const anyHeld = useHeldPicksStore((s) => s.picks[picksKey])
  // A conversation can go on with another source by itself, and what was
  // picked for it counts there too, as far as that offers it.
  const heldSource = persisted ? null : source
  const held =
    anyHeld && heldFor(anyHeld, { agentType, source: heldSource })
      ? anyHeld
      : null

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
    turnOpen: turnRuns,
    held: heldOptions,
  })

  // A conversation follows the backend's record of the mode picked for its
  // next message; a draft its own pick (codeg#1179).
  const recordedMode = expected ? settings?.next_mode : conn.composerModeId
  const pickedMode = persisted
    ? (held?.mode ?? recordedMode ?? (connIsForOtherAgent ? null : modeId))
    : modeId
  const picksAgent = atPick !== null
  const selectedModeId = useMemo(() => {
    if (!modes || modes.available_modes.length === 0) return null
    // Without one the user is still to pick it.
    if (picksAgent) return modes.current_mode_id || null
    if (modes.available_modes.some((mode) => mode.id === pickedMode)) {
      return pickedMode
    }
    return modes.current_mode_id ?? modes.available_modes[0].id
  }, [modes, pickedMode, picksAgent])

  // The conversation may be open in several places: one of those that can
  // sets what is held for it and records what it is set to, and another once
  // that one is gone.
  const [id] = useState(() => randomUUID())
  const setter = useHeldPicksStore((s) => s.setters[picksKey])
  const sets = setter === id
  useEffect(() => {
    if (!accepting) return
    return () => releaseHeldPicks(picksKey, id)
  }, [accepting, id, picksKey])
  useEffect(() => {
    if (accepting && setter === undefined) claimHeldPicks(picksKey, id)
  }, [accepting, id, picksKey, setter])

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
  const {
    modes: connModes,
    configOptions: connOptions,
    promptCapabilities: connPrompt,
  } = conn
  const settled = accepting && held === null
  useEffect(() => {
    if (!settled || runsOn === null || partial) return
    rememberAgentOptions(
      agentType,
      runsOn,
      {
        modes: connModes?.available_modes ?? [],
        options: configOptions,
        prompt: connPrompt,
      },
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
    connPrompt,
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
    // By one only: two that differ for a moment would take turns at it.
    if (!sets) return
    if (!settled || conversationId === null || row === undefined) return
    const { mode, options } = settingValuesOf(connModes, connOptions)
    noteConversationSettings(conversationId, agentType, {
      mode: mode ?? undefined,
      next_mode: composerModeId,
      options: { ...options },
    })
  }, [
    agentType,
    composerModeId,
    connModes,
    connOptions,
    conversationId,
    row,
    sets,
    settled,
  ])

  // ── Changing them ──

  const current = {
    conn,
    accepting,
    held,
    source: heldSource,
    modes,
    published,
    configOptions,
  }
  const latest = useRef(current)
  useEffect(() => {
    latest.current = current
  })
  const t = useTranslations("SourceMenu")
  const { change } = agents
  const changePick = useCallback(
    (changed: AgentPickChange) => {
      void change(changed).then((how) => {
        if (how.type !== "failed" && how.type !== "busy") return
        // It is as it was before.
        toast.error(t("staysFailed"), {
          description:
            how.type === "busy"
              ? t("busy.description", {
                  name: getAgentLabel(agentType),
                  tasks: how.tasks.join(", "),
                })
              : (whyNotSwitched(how.error) ?? toErrorMessage(how.error)),
        })
      })
    },
    [agentType, change, t]
  )
  // The last value picked for each, for a pick that comes back untaken after
  // a newer one was made.
  const picked = useRef(new Map<string, string>())
  const changeOption = useCallback(
    (configId: string, valueId: string) => {
      const now = latest.current
      if (picksAgent) {
        const option = now.published.find(({ id }) => id === configId)
        if (option) changePick(pickChangeOf(option, valueId))
        return
      }
      // The first message is on its way: it runs with what was showing.
      if (now.conn.selectorsLocked) return
      picked.current.set(configId, valueId)
      const saveAsDefault = isDraftForDefaults()
      const hold = () => {
        if (picked.current.get(configId) !== valueId) return
        const of = { agentType, source: latest.current.source }
        holdOption(picksKey, of, configId, valueId)
      }
      const afterTurn = now.configOptions.some(
        (option) => option.id === configId && option.afterTurn
      )
      // Behind the ones that wait, or it would be overtaken by them.
      if (now.accepting && now.held === null && !afterTurn) {
        void setConfigOption(configId, valueId, { saveAsDefault }).then(
          (taken) => {
            if (taken === false || taken === "later") hold()
          }
        )
        return
      }
      if (saveAsDefault) saveConfigPreference(agentType, configId, valueId)
      hold()
    },
    [
      agentType,
      changePick,
      isDraftForDefaults,
      picksAgent,
      picksKey,
      setConfigOption,
    ]
  )
  const changeMode = useCallback(
    (nextModeId: string) => {
      if (picksAgent) {
        changePick({ mode: nextModeId })
        return
      }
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
      holdMode(picksKey, { agentType, source: now.source }, nextModeId)
    },
    [agentType, changePick, isDraftForDefaults, picksAgent, picksKey, setModeId]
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
    // Those of the agent it is with wait: the pick may be taken back.
    if (picksAgent) return
    if (held === null) {
      dropHeldPicks(picksKey)
      return
    }
    if (!accepting || !sets || answerDue) return
    const settle = (done: Promise<PickTaken>, drop: () => void) => {
      setting.current = true
      const goOn = () => {
        setting.current = false
        setApplied((count) => count + 1)
      }
      void done.then((taken) => {
        // Another turn has begun, which isn't known here yet.
        if (taken === "later") {
          setTimeout(goOn, PICK_AGAIN_MS)
          return
        }
        // Not taken: the connection has just gone, so it waits for the next,
        // which may be up already. Or asked for again from where the view was
        // moved to, which drops it.
        if (taken === true) drop()
        goOn()
      })
    }
    const [next] = Object.entries(held.options)
    if (next) {
      const [id, value] = next
      const drop = () => dropHeldOption(picksKey, id, value)
      const option = connOptions?.find((candidate) => candidate.id === id)
      const shown = configOptions.find((candidate) => candidate.id === id)
      if (
        !option ||
        shown?.lock ||
        !configOptionOffers(option, value) ||
        // Picked back during a turn, too: nothing is left to wait for. What
        // only shows, as it was asked for, may still not be taken.
        (configOptionValue(option) === value && !conn.optionsUnanswered)
      ) {
        drop()
        return
      }
      if (shown?.afterTurn) return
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
      () => dropHeldMode(picksKey, mode)
    )
  }, [
    accepting,
    answerDue,
    anyHeld,
    applied,
    configOptions,
    conn.optionsUnanswered,
    connOptions,
    held,
    picksAgent,
    picksKey,
    sets,
    setConfigOption,
    setModeId,
  ])

  return {
    modes,
    configOptions,
    modelsNeedSignIn,
    selectedModeId,
    // The session there is belongs to the agent before.
    promptCapabilities: atPick ? (known?.prompt ?? TEXT_ONLY) : connPrompt,
    onAttachmentsHeld: untold ? sendOnceTold : undefined,
    loading:
      !live &&
      known === null &&
      (atPick ? asks && asked.error === null : starting),
    // Until a session can take them, nothing is sent to it either; nor
    // during a turn, whose end some of them wait for.
    holding: held !== null && accepting && !turnRuns,
    changeOption,
    changeMode,
  }
}
