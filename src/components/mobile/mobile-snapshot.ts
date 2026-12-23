// The conversation list this phone last showed for this computer, kept so
// that opening the app shows it at once, while the computer is still being
// reached. In the mobile app only: there the page itself comes from the
// phone, and each computer's pages have an origin (and storage) of their
// own, cleared when the computer is removed. In a browser the page is not
// there before the server is.

import type {
  DbConversationSummary,
  FolderDetail,
  InboxSummary,
} from "@/lib/types"
import { isNativeShell } from "@/lib/transport/detect"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { restoreInboxSummary, useInboxStore } from "@/stores/inbox-store"

const STORAGE_KEY = "codeg:mobile-snapshot"
/** Raised when what is kept changes shape: an older one is left alone. */
const SNAPSHOT_VERSION = 1
/** The latest conversations kept, besides the pinned ones and the inbox's:
 *  a few screens' worth. */
const RECENT_KEPT = 60
/** Changes come in bursts (every turn, every rename): written once they
 *  settle. */
const SAVE_DELAY_MS = 1_500

interface MobileSnapshot {
  version: number
  conversations: DbConversationSummary[]
  folders: FolderDetail[]
  allFolders: FolderDetail[]
  inbox: InboxSummary
}

function readSnapshot(): MobileSnapshot | null {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY)
    if (!raw) return null
    const kept = JSON.parse(raw) as Partial<MobileSnapshot> | null
    if (
      kept?.version !== SNAPSHOT_VERSION ||
      !Array.isArray(kept.conversations) ||
      !Array.isArray(kept.folders) ||
      !Array.isArray(kept.allFolders) ||
      !Array.isArray(kept.inbox?.items)
    ) {
      return null
    }
    return kept as MobileSnapshot
  } catch {
    return null
  }
}

/** Puts the kept list into the stores. Before anything that reads them is
 *  mounted, so that the first thing drawn is the list. */
export function restoreMobileSnapshot(): void {
  if (!isNativeShell()) return
  const kept = readSnapshot()
  if (!kept) return
  useAppWorkspaceStore.getState().restoreLists(kept)
  restoreInboxSummary(kept.inbox)
}

/** What to keep of the lists, or null while they are not the computer's own
 *  (kept ones, or ones not loaded yet). */
function takeSnapshot(): MobileSnapshot | null {
  const {
    conversations,
    conversationsHydrated,
    conversationsError,
    folders,
    allFolders,
    foldersHydrated,
  } = useAppWorkspaceStore.getState()
  const { summary, live } = useInboxStore.getState()
  if (!conversationsHydrated || conversationsError !== null) return null
  if (!foldersHydrated || summary === null || !live) return null
  const inInbox = new Set(summary.items.map((item) => item.conversation_id))
  const listed = conversations.filter(
    (c) => c.parent_id == null && (c.kind === "regular" || c.kind === "chat")
  )
  const latest = new Set(
    listed
      .map((c) => ({ id: c.id, at: Date.parse(c.updated_at) || 0 }))
      .sort((a, b) => b.at - a.at)
      .slice(0, RECENT_KEPT)
      .map((c) => c.id)
  )
  return {
    version: SNAPSHOT_VERSION,
    conversations: listed.filter(
      (c) => c.pinned_at != null || inInbox.has(c.id) || latest.has(c.id)
    ),
    folders,
    allFolders,
    inbox: summary,
  }
}

function saveSnapshot(): void {
  const snapshot = takeSnapshot()
  if (!snapshot) return
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(snapshot))
  } catch {
    // A full quota: the next opening starts without the list.
  }
}

/** Keeps the snapshot current while the phone UI is up. Returns the undo. */
export function followMobileSnapshot(): () => void {
  if (!isNativeShell()) return () => {}
  let timer: ReturnType<typeof setTimeout> | null = null
  const save = () => {
    timer = null
    saveSnapshot()
  }
  const later = () => {
    timer ??= setTimeout(save, SAVE_DELAY_MS)
  }
  const now = () => {
    if (timer === null) return
    clearTimeout(timer)
    save()
  }
  // The app may be ended in the background, without another word.
  const onHidden = () => {
    if (document.visibilityState === "hidden") now()
  }
  const offLists = useAppWorkspaceStore.subscribe((state, prev) => {
    if (
      state.conversations !== prev.conversations ||
      state.folders !== prev.folders ||
      state.allFolders !== prev.allFolders
    ) {
      later()
    }
  })
  const offInbox = useInboxStore.subscribe(later)
  document.addEventListener("visibilitychange", onHidden)
  window.addEventListener("pagehide", now)
  return () => {
    offLists()
    offInbox()
    document.removeEventListener("visibilitychange", onHidden)
    window.removeEventListener("pagehide", now)
    if (timer !== null) clearTimeout(timer)
  }
}
