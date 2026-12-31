// Which sign-ins are on screen, in any window of this browser or app: the
// others are told of by a notice when they are done (`sign-in-notices`).
import type { AgentInstanceId } from "@/lib/agent-contract"

const WATCHED_KEY = "codeg.sign-in.watched"
const TOLD_KEY = "codeg.sign-in.told"

/** How long a window that was closed without a word counts as watching: no
 *  sign-in takes longer. */
const FORGET_AFTER_MS = 20 * 60_000

type Watched = Record<AgentInstanceId, number>

function read(): Watched {
  try {
    const held: unknown = JSON.parse(localStorage.getItem(WATCHED_KEY) ?? "{}")
    if (typeof held !== "object" || held === null) return {}
    const now = Date.now()
    return Object.fromEntries(
      Object.entries(held as Watched).filter(
        ([, since]) =>
          typeof since === "number" && now - since < FORGET_AFTER_MS
      )
    )
  } catch {
    return {}
  }
}

function write(change: (held: Watched) => void): void {
  try {
    const held = read()
    change(held)
    localStorage.setItem(WATCHED_KEY, JSON.stringify(held))
  } catch {
    // Without storage every sign-in is told of, one on screen too.
  }
}

/** The sign-in of `instance` is on screen until the answer is called. */
export function watchSignIn(instance: AgentInstanceId): () => void {
  const release = () => {
    window.removeEventListener("pagehide", release)
    write((held) => {
      delete held[instance]
    })
  }
  window.addEventListener("pagehide", release)
  write((held) => {
    held[instance] = Date.now()
  })
  return release
}

export function isSignInWatched(instance: AgentInstanceId): boolean {
  return instance in read()
}

/** Whether this window is the one to tell of flow `id`: the first to ask. */
export function takesNotice(id: number): boolean {
  try {
    if (localStorage.getItem(TOLD_KEY) === String(id)) return false
    localStorage.setItem(TOLD_KEY, String(id))
  } catch {
    // Each window tells of it then.
  }
  return true
}
