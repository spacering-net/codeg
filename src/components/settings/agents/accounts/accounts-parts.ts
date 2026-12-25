import { createContext, useContext, type ReactNode } from "react"

import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

import type { AccountListItem } from "./account-model"

/**
 * What the Accounts section (`AgentAccountsSection`, the one state holder)
 * hands the layout that draws it: the desktop's list with the chosen
 * account's details opened under its row (`renderAgentAccountsLayout`, the
 * default), or the phone's list, then an account's details as a level of its
 * own (`sub=<kind>/<instance>`, `components/mobile/settings/agents/`). A
 * layout only places these; the requests, their toasts and the dialogs stay
 * in the section.
 */
export interface AgentAccountsParts {
  kind: AgentType
  /** The agent's name. */
  agent: string
  /** The accounts are on their way; nothing below is meaningful yet. */
  loading: boolean
  /** Why the accounts (or the ways to add one) couldn't be loaded. */
  error: string | null
  /** The live accounts: the default one first, then the added ones. */
  accounts: AccountListItem[]
  selectedId: AgentInstanceId | null
  /** The account `selectedId` names, `null` when it names none. */
  selected: AccountListItem | null
  /** Opens an account's details (`null` closes them). */
  select: (id: AgentInstanceId | null) => void
  /** Opens the add account dialog. */
  addAccount: () => void
  /** The ways to add an account are known and there is at least one. */
  canAddAccount: boolean
  /** Opens the sign-in dialog for an account. */
  signIn: (id: AgentInstanceId) => void
  /** "Repair shared folder" for an account. */
  repair: (id: AgentInstanceId) => void
  /** Accounts with a request under way: their controls wait. */
  busy: ReadonlySet<AgentInstanceId>
  /** The selected account's editor at its natural height; `null` with none. */
  detail: ReactNode | null
  /** The global "Switch accounts automatically on usage limits". */
  autoSwitch: AccountsAutoSwitch
  /** The backup accounts' order, dragged into place. */
  backups: AccountsBackupOrder
  /** The add, sign-in and delete dialogs: rendered by every layout. */
  dialogs: ReactNode
}

export interface AccountsAutoSwitch {
  /** `null` until it is read (or when it couldn't be). */
  on: boolean | null
  /** Saving it: the switch waits. */
  busy: boolean
  set: (on: boolean) => void
}

/**
 * Dragging the backups into a new order (motion's `Reorder`, keyed by
 * account id): each move is shown as a row passes another, and the order is
 * saved when the drag ends.
 */
export interface AccountsBackupOrder {
  /** The accounts marked "Use as backup", in the order they're tried. */
  items: AccountListItem[]
  /** The order a drag has reached, shown and not saved yet. */
  preview: (next: AgentInstanceId[]) => void
  /** Saves the order last previewed, if any (a drag let go). */
  commit: () => void
  /** An order is being saved: the handles are disabled meanwhile. */
  busy: boolean
}

/** Lays the parts out with `render`. A component of its own, so that what
 *  `render` returns sits under the section as one element. */
export function AgentAccountsLayout({
  parts,
  render,
}: {
  parts: AgentAccountsParts
  render: (parts: AgentAccountsParts) => ReactNode
}): ReactNode {
  return render(parts)
}

/**
 * How the section is laid out and who keeps its selection, for a section
 * mounted by someone else (the agents page mounts it with only its `kind`):
 * the phone's agents layout provides this around the page, and props given
 * to the section itself win over it.
 */
export interface AgentAccountsLayoutOptions {
  /**
   * The account whose details are shown, when the owner keeps it (given,
   * even `null`): the section then never opens or closes one itself, and an
   * id that names no account of this kind is the owner's to drop. Left out,
   * the section keeps its own.
   */
  selectedInstance?: AgentInstanceId | null
  /** An account was opened (`null`: closed, or the open one was deleted). */
  onSelectInstance?: (id: AgentInstanceId | null) => void
  /** Lays the section out from its parts; the desktop's by default. */
  renderLayout?: (parts: AgentAccountsParts) => ReactNode
}

const noOptions: AgentAccountsLayoutOptions = {}

export const AgentAccountsLayoutContext = createContext(noOptions)

export function useAgentAccountsLayoutOptions(): AgentAccountsLayoutOptions {
  return useContext(AgentAccountsLayoutContext)
}
