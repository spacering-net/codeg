/**
 * Ownership of the tunnel and the generation every App client is bound to.
 *
 * One browser profile on one Shell origin serves one Host at a time: the
 * owner is the Shell tab whose tunnel carries the App's requests. Each change
 * of owner (or of the Host it serves) starts a new generation. A client (an
 * App document, its workers, its nested frames) is bound to the generation
 * that was current when the worker first saw it, and is refused once that
 * generation is over, so a page that belonged to one Host can never send a
 * request to the next one.
 *
 * Pure state transitions; `src/sw.ts` persists the state and performs the
 * effects (messages, navigations).
 */

export interface Owner {
  shellClientId: string
  hostId: string
  gen: number
}

export interface OwnerState {
  owner: Owner | null
  /** Highest generation ever handed out; generations never repeat. */
  lastGen: number
  /** clientId → generation. */
  bindings: Record<string, number>
  /** A hand-over is in progress: nothing reaches any Host. */
  switching: boolean
}

export function initialOwnerState(): OwnerState {
  return { owner: null, lastGen: 0, bindings: {}, switching: false }
}

export interface ClaimRequest {
  clientId: string
  hostId: string
  force: boolean
}

export type ClaimDecision =
  /** The claimant already owns this Host. */
  | { kind: "keep"; gen: number }
  /**
   * The claimant becomes the owner under a new generation. `previous` is the
   * live owner that must be revoked first, if any.
   */
  | { kind: "grant"; gen: number; previous: Owner | null }
  /** Another live tab owns it; ask the user before taking over. */
  | { kind: "busy"; owner: Owner }

/**
 * `ownerAlive`: whether the current owner's window still exists. A gone
 * owner is replaced without asking; a live one only when `force` is set
 * (the user pressed "open here"), never silently after a timeout.
 */
export function decideClaim(
  state: OwnerState,
  claim: ClaimRequest,
  ownerAlive: boolean
): ClaimDecision {
  const current = state.owner
  const next = Math.max(state.lastGen, current?.gen ?? 0) + 1
  if (!current) return { kind: "grant", gen: next, previous: null }
  if (current.shellClientId === claim.clientId) {
    // The same tab switching Hosts starts a new generation too, so its old
    // App frame's clients are cut off from the new Host.
    return current.hostId === claim.hostId
      ? { kind: "keep", gen: current.gen }
      : { kind: "grant", gen: next, previous: null }
  }
  if (ownerAlive && !claim.force) return { kind: "busy", owner: current }
  return { kind: "grant", gen: next, previous: ownerAlive ? current : null }
}

/** The state after a grant was carried out. */
export function applyGrant(
  state: OwnerState,
  clientId: string,
  hostId: string,
  gen: number
): OwnerState {
  return {
    ...state,
    owner: { shellClientId: clientId, hostId, gen },
    lastGen: Math.max(state.lastGen, gen),
  }
}

export interface RequestClients {
  /** `FetchEvent.clientId`: the requesting client ("" if none). */
  clientId: string
  /** `FetchEvent.resultingClientId`: the document a navigation creates. */
  resultingClientId: string
  /** `request.mode === "navigate"`. */
  navigate: boolean
}

export type RefusalReason = "switching" | "no_owner" | "switched"

export type Admission =
  | {
      ok: true
      gen: number
      /** A client seen for the first time, to bind to `gen`. */
      bind: string | null
    }
  | { ok: false; reason: RefusalReason }

/**
 * Whether a request that would go to the Host may, and under which
 * generation.
 *
 * - Subresource requests come from `clientId`: an unknown client is bound to
 *   the current generation, a known one must still be in it.
 * - Navigations bind the document they create (`resultingClientId`). Their
 *   `clientId`, when a browser reports the initiator there at all, is only
 *   checked, never bound: an initiator from an old generation is refused.
 */
export function admitRequest(
  state: OwnerState,
  ids: RequestClients
): Admission {
  if (state.switching) return { ok: false, reason: "switching" }
  const owner = state.owner
  if (!owner) return { ok: false, reason: "no_owner" }
  const gen = owner.gen
  const from = ids.clientId ? state.bindings[ids.clientId] : undefined
  if (from !== undefined && from !== gen) {
    return { ok: false, reason: "switched" }
  }
  if (ids.navigate) {
    const target = ids.resultingClientId
    if (!target) return { ok: true, gen, bind: null }
    const bound = state.bindings[target]
    if (bound !== undefined && bound !== gen) {
      return { ok: false, reason: "switched" }
    }
    return { ok: true, gen, bind: bound === undefined ? target : null }
  }
  if (!ids.clientId) return { ok: true, gen, bind: null }
  return { ok: true, gen, bind: from === undefined ? ids.clientId : null }
}

/**
 * Drops the bindings of clients that no longer exist. Ids in `keep` stay
 * whether listed or not: a navigation binds the document it creates before
 * that document shows up among the clients.
 */
export function pruneBindings(
  bindings: Record<string, number>,
  liveClientIds: ReadonlySet<string>,
  keep: ReadonlySet<string> = new Set()
): Record<string, number> {
  const kept: Record<string, number> = {}
  for (const [id, gen] of Object.entries(bindings)) {
    if (liveClientIds.has(id) || keep.has(id)) kept[id] = gen
  }
  return kept
}

export interface ClientInfo {
  id: string
  type: string
  frameType: string
  url: string
}

/**
 * The top-level windows to send to the "switched" page when `previous` loses
 * ownership to `claimantId` under `newGen`: the old owner's Shell tab and any
 * other top-level window bound to an older generation (an App page the old
 * App opened in a tab of its own). Navigating a top-level window takes its
 * frames with it.
 */
export function revokeTargets(
  clients: readonly ClientInfo[],
  previous: Owner,
  bindings: Record<string, number>,
  newGen: number,
  claimantId: string,
  switchedPath: string
): string[] {
  const out: string[] = []
  for (const c of clients) {
    if (c.id === claimantId) continue
    if (c.type !== "window" || c.frameType !== "top-level") continue
    if (pathOf(c.url) === switchedPath) continue
    const bound = bindings[c.id]
    if (
      c.id === previous.shellClientId ||
      (bound !== undefined && bound < newGen)
    ) {
      out.push(c.id)
    }
  }
  return out
}

function pathOf(url: string): string {
  try {
    return new URL(url).pathname
  } catch {
    return ""
  }
}
