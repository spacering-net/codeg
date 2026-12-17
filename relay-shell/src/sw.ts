/**
 * The relay Shell's service worker (`/__relay/sw.js`, scope `/`, a classic
 * script: no top-level await, no `import` left after bundling).
 *
 * It makes the App — the Host's own web UI, loaded into a same-origin frame
 * of the Shell page — believe it talks to an ordinary web server: every App
 * request is handed to the Shell page that owns the tunnel, which sends it
 * to the Host and streams the answer back.
 *
 * Routing (`sw/routing.ts`): Shell files and Shell navigations are served
 * from the Shell cache when the cached copy hashes to the value built into
 * this script, else from the relay (`sw/shell-cache.ts`); `/sw.js`, the
 * relay's own API and other origins go to the network; everything else is
 * forwarded.
 *
 * Ownership (`sw/owner.ts`): one Shell tab owns the tunnel at a time, under a
 * generation number. Clients are bound to the generation current when first
 * seen and refused (503, `x-codeg-relay: switched`) once it is over. While a
 * hand-over is in progress every forwarded request gets 503
 * (`x-codeg-relay: switching`). State is persisted in IndexedDB
 * (`sw/store.ts`) and read before the first routing decision of a new worker.
 * Bindings of clients that no longer exist are pruned when a claim is
 * answered and whenever the table grows past `BINDINGS_PRUNE_AT`.
 *
 * Page ↔ worker protocol (types in `sw/protocol.ts`):
 *
 *   page → worker, posted to the active worker with a reply port:
 *     {type:"shell-hello", v:1, gen}     → {type:"sw-ready", v:1, gen, owner}
 *         The Shell is up. `gen` is the generation the page believes it
 *         owns (null at start); `owner` says whether it still does.
 *     {type:"claim", v:1, hostId, force}  → {type:"claim-ok", v:1, gen}
 *                                          | {type:"claim-busy", v:1}
 *         Become the owner for `hostId`. A live owner in another tab is
 *         replaced only with `force` (the user chose "open here"). Before
 *         answering, the worker revokes the old owner: it posts
 *         {type:"revoked", v:1, gen} to its windows and navigates them to
 *         /__relay/switched. The page creates the App frame only after
 *         claim-ok.
 *   page → worker, no reply:
 *     {type:"host-build", v:1, gen, buildId}  the Host's build id (from the
 *         tunnel's `ready`): selects the `/_next/static` cache, drops others.
 *     {type:"claim-clients", v:1}  take control of uncontrolled Shell pages
 *         (a hard reload leaves the page uncontrolled).
 *
 *   worker → owner page, one per forwarded request, transferring port2 of a
 *   fresh MessageChannel:
 *     {type:"fetch", v:1, gen, method, path, query, headers, body, bytes}
 *         `body` is "none", "buffer" (all of it in `bytes`) or "stream".
 *         The page handles it only if `gen` is its own generation.
 *
 *   on that port, page → worker:
 *     {type:"body-pull"}          send the next request body piece
 *     {type:"head", status, headers, body}   the response head; `body`
 *                                 false means there is none
 *     {type:"fail", reason}       no response ("tunnel" → 502,
 *                                 "switched" → 503)
 *     {type:"chunk", data} | {type:"end"} | {type:"error"}   one answer
 *                                 per "pull"
 *   worker → page:
 *     {type:"body-chunk", data} | {type:"body-end"} | {type:"body-error"}
 *                                 one answer per "body-pull"; body-error
 *                                 also when the body exceeds
 *                                 SW_MAX_REQUEST_BODY (the browser gets 413)
 *     {type:"pull"}               the browser wants more response body
 *     {type:"cancel"}             the browser dropped the response, or the
 *                                 worker gave up: reset the tunnel stream
 *
 * No response head within 60 s → 504, or within the App's own timeout plus
 * 10 s when the request says it (`x-codeg-timeout-ms`, `sw/forward.ts`);
 * the cancel resets the tunnel stream. The tunnel has no head deadline of its
 * own. When the browser reports that the App aborted a request
 * (`request.signal`), the exchange is cancelled the same way. A status
 * outside 200..599 → 502.
 *
 * Browsers bound how long one fetch event may stay unsettled (Chromium and
 * Firefox stop the worker after about 5 minutes), so the App sends calls it
 * expects to run longer over its port to the Shell page instead
 * (`app-bridge/bridge.ts`, `http`).
 *
 *   worker → a Shell window, after a click on a push notification of the
 *   computer this origin's Shell serves (`sw/push.ts`):
 *     {type:"codeg-open-conversation", v:1, hostId, conversationId}
 *         The page forwards it to the App once the App is ready and only if
 *         its tunnel is connected to `hostId`. With no Shell window open the
 *         worker opens `/#open=<hostId>:<conversationId>` instead.
 */
import { SW_MAX_REQUEST_BODY } from "./proto/wire.ts"
import { headerPairs, planRequestBody, setHeaderPair } from "./sw/body.ts"
import {
  isCacheableStatic,
  isStorableStatic,
  nextCacheName,
  staleNextCaches,
  staleShellCaches,
} from "./sw/cache.ts"
import {
  APP_TIMEOUT_HEADER,
  forwardRequest,
  headTimeoutFor,
  relayResponse,
  type ForwardBody,
} from "./sw/forward.ts"
import {
  admitRequest,
  applyGrant,
  decideClaim,
  pruneBindings,
  revokeTargets,
  type OwnerState,
} from "./sw/owner.ts"
import {
  SWITCHED_PATH,
  isObjectWithType,
  type SwReply,
  type SwRevokedMessage,
} from "./sw/protocol.ts"
import {
  buildNotification,
  handleNotificationClick,
  onPushSubscriptionChange,
  parsePushPayload,
} from "./sw/push.ts"
import { SHELL_ASSETS, SHELL_DOCUMENT, classifyRequest } from "./sw/routing.ts"
import {
  parseShellDigests,
  precacheShell,
  serveShellAsset,
  type ShellCacheDeps,
} from "./sw/shell-cache.ts"
import {
  emptyPersistedState,
  loadPersistedState,
  savePersistedState,
  type PersistedState,
} from "./sw/store.ts"

declare const self: ServiceWorkerGlobalScope
/**
 * SHA-256 of every Shell file, a JSON string the build substitutes
 * (`scripts/build-relay-shell.mjs`).
 */
declare const __RELAY_SHELL_DIGESTS__: string

/** A revoked tab that does not navigate within this is left behind. */
const NAVIGATE_TIMEOUT_MS = 3_000
/** Bindings beyond this many are checked against the live clients. */
const BINDINGS_PRUNE_AT = 64
/**
 * A binding this recent is never pruned: the document a navigation creates
 * is bound before it exists, and may not be listed among the clients yet.
 */
const BINDING_GRACE_MS = 60_000

// ---------------------------------------------------------------------------
// State

interface WorkerState extends OwnerState {
  buildId: string | null
}

let statePromise: Promise<WorkerState> | null = null

async function loadState(): Promise<WorkerState> {
  let persisted: PersistedState
  try {
    persisted = await loadPersistedState()
  } catch {
    persisted = emptyPersistedState()
  }
  return { ...persisted, switching: false }
}

function state(): Promise<WorkerState> {
  if (!statePromise) statePromise = loadState()
  return statePromise
}

// Writes are chained so they land in order; a failed write is not fatal
// (the in-memory state stays right for this worker's life).
let writeChain: Promise<void> = Promise.resolve()

function persist(st: WorkerState): Promise<void> {
  const snapshot: PersistedState = {
    owner: st.owner,
    lastGen: st.lastGen,
    bindings: { ...st.bindings },
    buildId: st.buildId,
  }
  const write = writeChain.then(() => savePersistedState(snapshot))
  writeChain = write.catch(() => {})
  return writeChain
}

// Claims run one at a time.
let claimChain: Promise<void> = Promise.resolve()

function serialized(task: () => Promise<void>): Promise<void> {
  const run = claimChain.then(task, task)
  claimChain = run.catch(() => {})
  return run
}

// ---------------------------------------------------------------------------
// Lifecycle

function shellRequest(asset: string): Request {
  // The relay answers the Shell document only to requests that accept HTML.
  return new Request(asset, {
    headers: asset === SHELL_DOCUMENT ? { accept: "text/html" } : {},
    cache: "no-cache",
  })
}

const shellCacheDeps: ShellCacheDeps = {
  caches,
  fetch: (request) => fetch(request),
  request: shellRequest,
  digests: parseShellDigests(__RELAY_SHELL_DIGESTS__),
}

self.addEventListener("install", (event) => {
  // A new Shell takes over at once: mobile tabs are rarely all closed, so a
  // waiting worker would wait forever. The page↔worker protocol is versioned
  // and the state lives in IndexedDB, so a running page keeps working.
  // Precaching never fails the install: the files are fetched on first use.
  event.waitUntil(
    precacheShell(SHELL_ASSETS, shellCacheDeps).then(() => self.skipWaiting())
  )
})

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      try {
        const names = await caches.keys()
        await Promise.all(staleShellCaches(names).map((n) => caches.delete(n)))
      } catch {
        // Old caches are dropped by a later version.
      }
      await self.clients.claim()
    })()
  )
})

// ---------------------------------------------------------------------------
// Fetch

self.addEventListener("fetch", (event) => {
  const request = event.request
  const route = classifyRequest(
    {
      url: request.url,
      method: request.method,
      mode: request.mode,
      destination: request.destination,
      referrer: request.referrer,
    },
    self.location.origin
  )
  if (route.kind === "network") return
  if (route.kind === "shell") {
    event.respondWith(
      serveShellAsset(route.asset, {
        ...shellCacheDeps,
        waitUntil: (promise) => event.waitUntil(promise),
        offline: () => relayResponse(503, "offline"),
      })
    )
    return
  }
  event.respondWith(
    forwardFetch(event).catch(() => relayResponse(502, "shell-error"))
  )
})

async function forwardFetch(event: FetchEvent): Promise<Response> {
  const request = event.request
  const st = await state()
  const admission = admitRequest(st, {
    clientId: event.clientId ?? "",
    resultingClientId: event.resultingClientId ?? "",
    navigate: request.mode === "navigate",
  })
  if (!admission.ok) {
    return relayResponse(
      503,
      admission.reason === "no_owner" ? "no-shell" : admission.reason
    )
  }
  if (admission.bind) {
    st.bindings[admission.bind] = admission.gen
    recentBinds.set(admission.bind, Date.now())
    if (Object.keys(st.bindings).length > BINDINGS_PRUNE_AT) {
      event.waitUntil(pruneAndPersist(st))
    } else {
      void persist(st)
    }
  }
  const owner = st.owner
  if (!owner) return relayResponse(503, "no-shell")
  const shell = await self.clients.get(owner.shellClientId)
  if (!shell) return relayResponse(503, "no-shell")

  const url = new URL(request.url)
  const buildId = st.buildId
  const hasRange = request.headers.has("range")
  const cacheable = isCacheableStatic(request.method, url.pathname, hasRange)
  const cacheName = cacheable && buildId ? nextCacheName(buildId) : null
  if (cacheName) {
    const hit = await caches
      .open(cacheName)
      .then((c) => c.match(request, { ignoreVary: true }))
      .catch(() => undefined)
    if (hit) return hit
  }

  const plan = planRequestBody({
    method: request.method,
    contentLength: request.headers.get("content-length"),
    hasStream: request.body != null,
    limit: SW_MAX_REQUEST_BODY,
  })
  let headers = headerPairs(request.headers)
  let body: ForwardBody = { kind: "none" }
  switch (plan.kind) {
    case "too_large":
      return relayResponse(413, "too-large")
    case "stream":
      if (request.body) body = { kind: "stream", stream: request.body }
      break
    case "buffer": {
      const bytes = await request.arrayBuffer()
      if (bytes.byteLength > SW_MAX_REQUEST_BODY) {
        return relayResponse(413, "too-large")
      }
      if (bytes.byteLength > 0) {
        body = { kind: "buffer", bytes }
        headers = setHeaderPair(
          headers,
          "content-length",
          String(bytes.byteLength)
        )
      }
      break
    }
    case "none":
      break
  }

  const ownerId = owner.shellClientId
  const response = await forwardRequest(
    {
      gen: admission.gen,
      method: request.method,
      path: url.pathname,
      query: url.search.replace(/^\?/, ""),
      headers,
      body,
    },
    {
      post: (message, transfer) => shell.postMessage(message, transfer),
      channel: () => new MessageChannel(),
      waitUntil: (promise) => event.waitUntil(promise),
      shellAlive: async () => (await self.clients.get(ownerId)) !== undefined,
      headTimeoutMs: headTimeoutFor(request.headers.get(APP_TIMEOUT_HEADER)),
      signal: request.signal,
    }
  )

  if (cacheName && isStorableStatic(response.status, response.headers)) {
    const copy = response.clone()
    event.waitUntil(
      caches
        .open(cacheName)
        .then((c) => c.put(request.url, copy))
        .catch(() => undefined)
    )
  }
  return response
}

// ---------------------------------------------------------------------------
// Bindings housekeeping

/** Client id → when this worker bound it (in memory only). */
const recentBinds = new Map<string, number>()

/** Ids bound within `BINDING_GRACE_MS`; forgets older entries. */
function protectedBinds(now: number = Date.now()): Set<string> {
  const keep = new Set<string>()
  for (const [id, at] of recentBinds) {
    if (now - at < BINDING_GRACE_MS) keep.add(id)
    else recentBinds.delete(id)
  }
  return keep
}

async function liveClientIds(): Promise<Set<string>> {
  const all = await self.clients.matchAll({
    includeUncontrolled: true,
    type: "all",
  })
  return new Set(all.map((c) => c.id))
}

/**
 * Drops the bindings of clients that are gone (every App document and
 * worker adds one) and persists the result. A failed client listing keeps
 * the table as it is.
 */
async function pruneAndPersist(st: WorkerState): Promise<void> {
  try {
    const live = await liveClientIds()
    st.bindings = pruneBindings(st.bindings, live, protectedBinds())
  } catch {
    // Pruned on a later occasion.
  }
  await persist(st)
}

// ---------------------------------------------------------------------------
// Push notifications (`sw/push.ts`)

function pushText(data: PushMessageData | null): string | null {
  if (!data) return null
  try {
    return data.text()
  } catch {
    return null
  }
}

function deviceLanguages(): string[] {
  const nav = self.navigator
  if (Array.isArray(nav.languages) && nav.languages.length > 0) {
    return [...nav.languages]
  }
  return nav.language ? [nav.language] : []
}

self.addEventListener("push", (event) => {
  // Every push must show a notification (`userVisibleOnly`), an unreadable
  // one included, or the browser may revoke the subscription.
  const { title, options } = buildNotification(
    parsePushPayload(pushText(event.data)),
    deviceLanguages()
  )
  event.waitUntil(self.registration.showNotification(title, options))
})

// The browser renewed (or dropped) the push subscription on its own.
self.addEventListener("pushsubscriptionchange", (event) =>
  onPushSubscriptionChange(event)
)

self.addEventListener("notificationclick", (event) => {
  const data: unknown = event.notification.data
  event.notification.close()
  event.waitUntil(
    handleNotificationClick(data, {
      state: async () => {
        const st = await state()
        return { owner: st.owner, bindings: st.bindings }
      },
      windows: async () => {
        const all = await self.clients.matchAll({
          type: "window",
          includeUncontrolled: true,
        })
        return all.map((c) => ({
          id: c.id,
          frameType: c.frameType,
          url: c.url,
          focused: c.focused,
        }))
      },
      focus: async (clientId) => {
        const client = await self.clients.get(clientId)
        if (!client || client.type !== "window") throw new Error("gone")
        await (client as WindowClient).focus()
      },
      post: async (clientId, message) => {
        // A window closed since it was focused misses the message.
        const client = await self.clients.get(clientId)
        client?.postMessage(message)
      },
      openWindow: async (url) => {
        await self.clients.openWindow(url)
      },
    })
  )
})

// ---------------------------------------------------------------------------
// Messages from Shell pages

function isWindowClient(source: unknown): source is WindowClient {
  return (
    typeof source === "object" &&
    source !== null &&
    (source as Client).type === "window" &&
    typeof (source as Client).id === "string"
  )
}

self.addEventListener("message", (event) => {
  event.waitUntil(onPageMessage(event).catch(() => undefined))
})

async function onPageMessage(event: ExtendableMessageEvent): Promise<void> {
  const data: unknown = event.data
  const source = event.source
  // Only top-level Shell documents speak this protocol; the App's frame is
  // nested and is ignored.
  if (!isObjectWithType(data) || data.v !== 1) return
  if (!isWindowClient(source) || source.frameType !== "top-level") return
  const reply = event.ports[0] as MessagePort | undefined
  const answer = (message: SwReply) => reply?.postMessage(message)

  switch (data.type) {
    case "claim-clients":
      await self.clients.claim()
      return
    case "shell-hello": {
      const st = await state()
      const gen = typeof data.gen === "number" ? data.gen : null
      answer({
        type: "sw-ready",
        v: 1,
        gen: st.owner?.gen ?? null,
        owner:
          gen !== null &&
          st.owner !== null &&
          st.owner.shellClientId === source.id &&
          st.owner.gen === gen,
      })
      return
    }
    case "claim": {
      const hostId = data.hostId
      if (typeof hostId !== "string" || hostId === "") return
      const force = data.force === true
      await serialized(() => claim(source, hostId, force, answer))
      return
    }
    case "host-build": {
      const buildId = data.buildId
      if (typeof buildId !== "string") return
      const st = await state()
      const owner = st.owner
      if (!owner || owner.shellClientId !== source.id) return
      if (owner.gen !== data.gen) return
      if (st.buildId !== buildId) {
        st.buildId = buildId
        await persist(st)
      }
      const names = await caches.keys()
      await Promise.all(
        staleNextCaches(names, buildId).map((n) => caches.delete(n))
      )
      return
    }
    default:
      return
  }
}

async function claim(
  source: WindowClient,
  hostId: string,
  force: boolean,
  answer: (message: SwReply) => void
): Promise<void> {
  const st = await state()
  const ownerAlive = st.owner
    ? (await self.clients.get(st.owner.shellClientId)) !== undefined
    : false
  const decision = decideClaim(
    st,
    { clientId: source.id, hostId, force },
    ownerAlive
  )
  if (decision.kind === "busy") {
    answer({ type: "claim-busy", v: 1 })
    return
  }
  if (decision.kind === "keep") {
    // A page reconnecting or reloading re-claims: a good moment to tidy up.
    await pruneAndPersist(st)
    answer({ type: "claim-ok", v: 1, gen: decision.gen })
    return
  }
  st.switching = true
  try {
    const all = await self.clients.matchAll({
      includeUncontrolled: true,
      type: "all",
    })
    if (decision.previous) {
      const targets = revokeTargets(
        all.map((c) => ({
          id: c.id,
          type: c.type,
          frameType: c.frameType,
          url: c.url,
        })),
        decision.previous,
        st.bindings,
        decision.gen,
        source.id,
        SWITCHED_PATH
      )
      const revoked: SwRevokedMessage = {
        type: "revoked",
        v: 1,
        gen: decision.previous.gen,
      }
      await Promise.all(
        all
          .filter((c) => targets.includes(c.id))
          .map((c) => revokeWindow(c, revoked))
      )
    }
    const next = applyGrant(st, source.id, hostId, decision.gen)
    st.owner = next.owner
    st.lastGen = next.lastGen
    st.bindings = pruneBindings(
      st.bindings,
      new Set(all.map((c) => c.id)),
      protectedBinds()
    )
    await persist(st)
  } finally {
    st.switching = false
  }
  answer({ type: "claim-ok", v: 1, gen: decision.gen })
}

async function revokeWindow(
  client: Client,
  message: SwRevokedMessage
): Promise<void> {
  try {
    client.postMessage(message)
  } catch {
    // Gone already.
  }
  if (client.type !== "window") return
  // A frozen background tab may never answer; it is cut off by its
  // generation anyway, the navigation only tidies its screen.
  const windowClient = client as WindowClient
  const navigate = windowClient.navigate(SWITCHED_PATH).catch(() => null)
  const timeout = new Promise<null>((resolve) => {
    setTimeout(() => resolve(null), NAVIGATE_TIMEOUT_MS)
  })
  await Promise.race([navigate, timeout])
}
