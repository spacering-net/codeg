import { createContext, useContext, type ReactNode } from "react"

import type {
  AgentInstanceId,
  KindSources,
  SigningIn,
} from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

import type { SourceItem } from "./source-view"

/** A way of the agent's own to connect it (Vertex AI, a gateway of its own),
 *  which its own editor sets up. */
export interface OtherWay {
  id: string
  label: string
  hint?: string
  open: () => void
}

/**
 * What `AgentSources`, the one state holder, hands the layout that draws it:
 * the desktop's, with a source's details opened under its row, or the phone's,
 * where they are a level of their own. A layout only places these; the
 * requests, their messages and the dialogs stay in the holder.
 */
export interface AgentSourcesParts {
  kind: AgentType
  /** The agent's name. */
  agent: string
  /** The sources are on their way; nothing below means anything yet. */
  loading: boolean
  /** Why they couldn't be read. */
  error: string | null
  current: KindSources | null
  /** The sources in their order. */
  items: SourceItem[]
  selectedId: AgentInstanceId | null
  /** The one `selectedId` names; `null` when it names none. */
  selected: SourceItem | null
  /** Opens a source's details; `null` closes them. */
  select: (id: AgentInstanceId | null) => void
  /** Opens "Add connection". */
  add: () => void
  /** What a row can do at once. */
  actions: SourceActions
  /** The sources with a request under way: their controls wait. */
  busy: ReadonlySet<AgentInstanceId>
  order: SourceOrder
  /** What the update changed for this agent, until the user saw it. */
  notice: ReactNode
  /** What to begin with, while there is no source. */
  start: ReactNode
  /** The preview and, with two sources or more, the questions. */
  rules: ReactNode
  /** The selected source's details at their natural height. */
  detail: ReactNode
  /** Rendered once by every layout. */
  dialogs: ReactNode
}

export interface SourceActions {
  setAutoUse: (item: SourceItem, on: boolean) => void
  signIn: (id: AgentInstanceId) => void
  /** Asks for another key, where that is entered in Codeg. */
  changeKey: (id: AgentInstanceId) => void
  repair: (id: AgentInstanceId) => void
  /** Finds out again whether it can be used. */
  recheck: (id: AgentInstanceId) => void
  /** Shows the sign-in of a login on its way, or starts it again. */
  resumeSignIn: (id: AgentInstanceId) => void
  /** Ends it: nothing is left of that login. */
  cancelSignIn: (one: SigningIn) => void
}

/** Dragging the sources into another order: shown at once, saved when the
 *  drag ends. */
export interface SourceOrder {
  preview: (ids: AgentInstanceId[]) => void
  commit: () => void
  /** Moves one up (-1) or down (1) and saves it: the handle's arrow keys. */
  move: (id: AgentInstanceId, step: 1 | -1) => void
}

/** Who keeps the open source and how the section is laid out, for a section
 *  mounted by someone else: the phone provides this around the page. Props of
 *  the section itself win over it. */
export interface AgentSourcesLayoutOptions {
  /**
   * The source whose details are open, when the owner keeps it (given, even
   * `null`): the section then never opens or closes one itself, and an id
   * that names none is the owner's to drop. Left out, it keeps its own.
   */
  focusSource?: AgentInstanceId | null
  /** One was opened; `null`: closed, or the open one was removed. */
  onFocusSource?: (id: AgentInstanceId | null) => void
  /** Lays the section out from its parts; the desktop's by default. */
  renderLayout?: (parts: AgentSourcesParts) => ReactNode
}

const NO_OPTIONS: AgentSourcesLayoutOptions = {}

export const AgentSourcesLayoutContext = createContext(NO_OPTIONS)

export function useAgentSourcesLayoutOptions(): AgentSourcesLayoutOptions {
  return useContext(AgentSourcesLayoutContext)
}
