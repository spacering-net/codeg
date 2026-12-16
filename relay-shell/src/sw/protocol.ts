/**
 * Messages between the Shell page and its service worker (internal to the
 * Shell: both halves ship in the same bundle, so this is not a cross-version
 * contract, but a page that outlives a worker update talks to the new worker,
 * hence the `v` field). The full exchange is described at the top of
 * `src/sw.ts`.
 *
 * This module holds only types and constants, so the page can import it too.
 */

export const SW_PROTOCOL_VERSION = 1

/** Where the worker script lives; registered with scope `/`. */
export const SW_SCRIPT_URL = "/__relay/sw.js"

/** The page a tab that lost ownership is sent to. */
export const SWITCHED_PATH = "/__relay/switched"

/** Response header the worker sets on answers it made up itself. */
export const RELAY_HEADER = "x-codeg-relay"

/** How a forwarded request's body travels to the page. */
export type BodyMode = "none" | "buffer" | "stream"

// ---------------------------------------------------------------------------
// Page → worker. Posted to the active worker; requests that expect an answer
// transfer a port and get exactly one reply on it.

export interface ShellHelloMessage {
  type: "shell-hello"
  v: 1
  /** The generation this page owns, or null before its first claim. */
  gen: number | null
}

export interface ClaimMessage {
  type: "claim"
  v: 1
  hostId: string
  /** The user chose "open here": take over a live owner. */
  force: boolean
}

export interface HostBuildMessage {
  type: "host-build"
  v: 1
  gen: number
  buildId: string
}

export interface ClaimClientsMessage {
  type: "claim-clients"
  v: 1
}

export type PageToSw =
  | ShellHelloMessage
  | ClaimMessage
  | HostBuildMessage
  | ClaimClientsMessage

export type SwReply =
  | {
      type: "sw-ready"
      v: 1
      /** Current owner generation, if any. */
      gen: number | null
      /** Whether the asking page owns `gen` it sent in its hello. */
      owner: boolean
    }
  | { type: "claim-ok"; v: 1; gen: number }
  | { type: "claim-busy"; v: 1 }

// ---------------------------------------------------------------------------
// Worker → page (the owner Shell window).

export interface SwFetchMessage {
  type: "fetch"
  v: 1
  gen: number
  method: string
  path: string
  /** Without the leading `?`; may be empty. */
  query: string
  headers: [string, string][]
  body: BodyMode
  /** The whole body when `body` is `"buffer"`. */
  bytes: ArrayBuffer | null
}

export interface SwRevokedMessage {
  type: "revoked"
  v: 1
  gen: number
}

/**
 * A push notification of this Shell's computer was clicked: open the
 * conversation. Posted to the Shell window the worker focused (not only the
 * owner); the page hands it to its App bridge, which checks `hostId` against
 * the computer it is actually connected to before forwarding.
 */
export interface SwOpenConversationMessage {
  type: "codeg-open-conversation"
  v: 1
  hostId: string
  /** The conversation's id on that computer. */
  conversationId: number
}

export type SwToPage =
  | SwFetchMessage
  | SwRevokedMessage
  | SwOpenConversationMessage

/** Reads a `codeg-open-conversation` message; null for anything else. */
export function parseOpenConversation(
  value: unknown
): { hostId: string; conversationId: number } | null {
  if (!isObjectWithType(value) || value.type !== "codeg-open-conversation") {
    return null
  }
  const { hostId, conversationId } = value
  if (typeof hostId !== "string" || hostId === "") return null
  if (
    typeof conversationId !== "number" ||
    !Number.isSafeInteger(conversationId) ||
    conversationId <= 0
  ) {
    return null
  }
  return { hostId, conversationId }
}

// ---------------------------------------------------------------------------
// On the port of one forwarded request.

/** Page → worker. */
export type ExchangeFromPage =
  | {
      type: "head"
      status: number
      headers: [string, string][]
      /** False when the response has no body (RESP_OPEN with FIN). */
      body: boolean
    }
  | { type: "fail"; reason: "tunnel" | "switched" }
  | { type: "chunk"; data: ArrayBuffer }
  | { type: "end" }
  | { type: "error" }
  /** The page wants the next piece of the request body. */
  | { type: "body-pull" }

/** Worker → page. */
export type ExchangeFromSw =
  /** Send the next piece of the response body. */
  | { type: "pull" }
  /** The browser no longer wants the response: reset the stream. */
  | { type: "cancel" }
  | { type: "body-chunk"; data: ArrayBuffer }
  | { type: "body-end" }
  | { type: "body-error" }

/** The part of `MessagePort` both ends use; tests pass in-memory fakes. */
export interface PortLike {
  postMessage(message: unknown, transfer?: Transferable[]): void
  onmessage: ((event: MessageEvent) => void) | null
}

export function isObjectWithType(
  value: unknown
): value is { type: string } & Record<string, unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as { type?: unknown }).type === "string"
  )
}

/**
 * The bytes of `chunk` as an `ArrayBuffer` the caller may transfer: the
 * chunk's own buffer when it covers it exactly, else a copy.
 */
export function ownedBuffer(chunk: Uint8Array): ArrayBuffer {
  const buffer = chunk.buffer
  if (
    buffer instanceof ArrayBuffer &&
    chunk.byteOffset === 0 &&
    chunk.byteLength === buffer.byteLength
  ) {
    return buffer
  }
  const copy = new ArrayBuffer(chunk.byteLength)
  new Uint8Array(copy).set(chunk)
  return copy
}
