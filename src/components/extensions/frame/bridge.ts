/**
 * The host side of an iframe panel's port (plan §8.4 "桥接"), as plain
 * logic: the hello check, `frame/ready`, forwarding the frame's requests to
 * `extensions_frame_call`, `frame/context` pushes, `frame/resize`, file
 * drags and revocation. The wire is `codeg_extension::frame` (Rust) and
 * `schema/samples/frame-*.json`; the other half is the SDK's
 * `@spacering-net/codeg-extension/frame`.
 *
 * Messages on the port are JSON-RPC 2.0 objects (structured clone, not
 * text). The frame is untrusted: everything it sends is checked before use,
 * and its identity is never taken from what it sends: the backend binds the
 * frame id to the panel and activation it registered.
 */

import {
  isMountFrameMethod,
  type MountFrameCallHandler,
} from "@/components/extensions/mounts/frame-calls"
import { toErrorMessage } from "@/lib/app-error"
import { EXT_ERROR_CODES, extErrorOf } from "@/lib/extensions/errors"
import {
  CODEG_API_VERSION,
  FRAME_WINDOW_METHODS,
  type ApiVersion,
  type CallOutcome,
  type ExtError,
  type FrameContext,
  type FrameFileDragParams,
  type FrameReadyParams,
  type FrameRevokeReason,
  type PanelContext,
  type PanelPlacement,
} from "@/lib/extensions/types.gen"

/** `codeg_extension::frame::FRAME_PROTOCOL_VERSION`. */
export const FRAME_PROTOCOL_VERSION = 1

/** `codeg_extension::frame::FRAME_HELLO_TYPE`. */
export const FRAME_HELLO_TYPE = "codeg-frame-hello"

/** `codeg_extension::frame::FRAME_READY` (host → frame). */
export const FRAME_READY = "frame/ready"

/** `codeg_extension::frame::FRAME_CONTEXT` (host → frame). */
export const FRAME_CONTEXT = "frame/context"

/** `codeg_extension::frame::FRAME_REVOKED` (host → frame). */
export const FRAME_REVOKED = "frame/revoked"

/** `codeg_extension::frame::FRAME_ACTION` (host → frame, API 1.3): a page
 *  header action without `command` was clicked. */
export const FRAME_ACTION = "frame/action"

/** `codeg_extension::frame::FRAME_FILE_DRAG` (host → frame, API 1.8): files
 *  dragged from the system over the frame. */
export const FRAME_FILE_DRAG = "frame/fileDrag"

/** `codeg_extension::frame::FRAME_WATCH_FILE_DRAG` (frame → host,
 *  notification, API 1.8): whether the frame wants them. */
export const FRAME_WATCH_FILE_DRAG = "frame/watchFileDrag"

/** `codeg_extension::frame::FRAME_REQUEST` (frame → host, request). */
export const FRAME_REQUEST = "frame/request"

/** `codeg_extension::frame::FRAME_RESIZE` (frame → host, notification). */
export const FRAME_RESIZE = "frame/resize"

/** `codeg_extension::frame::MAX_FRAME_HEIGHT`, in CSS pixels. */
export const MAX_FRAME_HEIGHT = 10_000

/** The shortest height a frame is given, in CSS pixels. */
export const MIN_FRAME_HEIGHT = 48

/**
 * The tallest height each placement allows. The side panel is narrow and
 * scrolls; a page may grow to the protocol's limit.
 */
export const PANEL_MAX_HEIGHT: Record<PanelPlacement, number> = {
  workspace: 4_000,
  page: MAX_FRAME_HEIGHT,
}

/**
 * The host API version for `frame/ready`: `codeg_extension::api::API_MAJOR`
 * and `API_MINOR`, as the contract exports them (`x-codeg-api`).
 */
export const FRAME_API_VERSION: ApiVersion = CODEG_API_VERSION

/** A window method's name (`x-codeg-window-calls`). */
export type FrameWindowMethod = (typeof FRAME_WINDOW_METHODS)[number]

/** Whether `method` is one of the window methods
 *  (`FRAME_WINDOW_METHODS`): `ui/openUrl`, `ui/open`, `ui/launchPanel`,
 *  `ui/setPageAction`. */
export function isFrameWindowMethod(
  method: string
): method is FrameWindowMethod {
  return (FRAME_WINDOW_METHODS as readonly string[]).includes(method)
}

/** Answers one window call (`./window-calls`); rejects with an
 *  `ExtError`. `live` says whether the frame may still act (not revoked,
 *  its activation current), for a call that awaits before acting;
 *  `frameId` is the calling iframe's. */
export type FrameWindowCallHandler = (
  method: FrameWindowMethod,
  params: unknown,
  live: () => boolean,
  frameId: string
) => Promise<unknown>

/** `methods` with the window methods added (once each), for
 *  `frame/ready`. */
export function withWindowMethods(methods: readonly string[]): string[] {
  const merged = [...methods]
  for (const method of FRAME_WINDOW_METHODS) {
    if (!merged.includes(method)) merged.push(method)
  }
  return merged
}

const JSONRPC = "2.0"

type RpcId = string | number

function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}

/**
 * Whether `data` is the hello `codeg_extension::frame::FrameWindowMessage`
 * of this bridge version carrying `credential`.
 */
export function isFrameHello(data: unknown, credential: string): boolean {
  return (
    isObject(data) &&
    data.type === FRAME_HELLO_TYPE &&
    data.version === FRAME_PROTOCOL_VERSION &&
    typeof data.credential === "string" &&
    credential !== "" &&
    data.credential === credential
  )
}

/**
 * A requested height clamped to `[MIN_FRAME_HEIGHT, min(MAX_FRAME_HEIGHT,
 * panelMax)]`; `null` for anything that is not a finite number.
 */
export function clampFrameHeight(
  height: unknown,
  panelMax: number
): number | null {
  if (typeof height !== "number" || !Number.isFinite(height)) return null
  const max = Math.max(
    MIN_FRAME_HEIGHT,
    Math.min(MAX_FRAME_HEIGHT, Math.floor(panelMax))
  )
  return Math.min(max, Math.max(MIN_FRAME_HEIGHT, Math.ceil(height)))
}

/** How a forwarded call reaches the backend (`callFrame` in `api.ts`). */
export type FrameCall = (args: {
  frameId: string
  method: string
  params?: unknown
  context?: PanelContext | null
}) => Promise<CallOutcome>

export interface FrameBridgeOptions {
  /** The host's end of the frame's `MessageChannel`. */
  port: MessagePort
  /** What `frame/ready` carries. */
  ready: FrameReadyParams
  /** The panel context sent with each call, read when the call is made. */
  panelContext: () => PanelContext | null
  /** Forwards one of the frame's requests. */
  call: FrameCall
  /** The frame asked for a height (unclamped, a finite number). */
  onResize: (height: number) => void
  /** The frame asked for file drags, or no longer wants them. */
  onWatchFileDrag?: (watch: boolean) => void
  /**
   * Whether the frame's activation is still the current one, read when an
   * answer is about to be posted: an answer that comes back after the
   * extension was disabled or updated revokes the port instead of reaching
   * the frame, even before the component has re-rendered.
   */
  isCurrent: () => boolean
  /**
   * The mount point's answers to its frame panel's mount calls
   * (`MOUNT_FRAME_METHODS`: a file viewer's buffer, a timeline item):
   * served in this window, never sent to the backend. Absent: every request
   * goes to `call`, as before.
   */
  mountCalls?: MountFrameCallHandler
  /**
   * The window's answers to the window methods (`ui/openUrl`, `ui/open`,
   * `ui/launchPanel`, `ui/setPageAction`): looked up first, served in this
   * window, never sent to the backend. Absent: they go to `call` (which
   * refuses them).
   */
  windowCalls?: FrameWindowCallHandler
}

/** The error a command failure (not the extension's) answers with. */
function commandFailure(error: unknown): ExtError {
  return (
    extErrorOf(error) ?? {
      code: EXT_ERROR_CODES.unavailable,
      message: toErrorMessage(error),
    }
  )
}

/**
 * One accepted port. Create it once the hello passed, then `start()`;
 * `revoke()` ends it for good (idempotent).
 */
export class FrameBridge {
  private readonly options: FrameBridgeOptions
  private revokedFlag = false
  private lastContext: string
  private readonly listener = (event: MessageEvent) => {
    this.receive(event.data)
  }

  constructor(options: FrameBridgeOptions) {
    this.options = options
    this.lastContext = JSON.stringify(options.ready.context)
  }

  /** Whether the port was revoked. */
  get revoked(): boolean {
    return this.revokedFlag
  }

  /** Listens on the port and sends `frame/ready`. */
  start(): void {
    if (this.revokedFlag) return
    this.options.port.addEventListener("message", this.listener)
    this.options.port.start()
    this.notify(FRAME_READY, this.options.ready)
  }

  /** Whether the frame may still be sent things; one of an activation that
   *  moved on is revoked here. */
  stillCurrent(): boolean {
    if (this.revokedFlag) return false
    if (this.options.isCurrent()) return true
    this.revoke("deactivated")
    return false
  }

  /**
   * Sends `frame/context` when `context` differs from what the frame has
   * (the one in `frame/ready` or the last push).
   */
  pushContext(context: FrameContext): void {
    if (this.revokedFlag) return
    const text = JSON.stringify(context)
    if (text === this.lastContext) return
    this.lastContext = text
    this.notify(FRAME_CONTEXT, context)
  }

  /**
   * Sends `frame/action {id}` (a page header action was clicked). A frame of
   * an activation that moved on is revoked instead.
   */
  sendAction(id: string): void {
    if (!this.stillCurrent()) return
    this.notify(FRAME_ACTION, { id })
  }

  /**
   * Sends `frame/fileDrag`. A frame of an activation that moved on is
   * revoked instead: it must not be given the files' paths.
   */
  sendFileDrag(params: FrameFileDragParams): void {
    if (!this.stillCurrent()) return
    this.notify(FRAME_FILE_DRAG, params)
  }

  /**
   * Sends `frame/revoked` and closes the port. Answers still in flight are
   * dropped when they arrive.
   */
  revoke(reason: FrameRevokeReason): void {
    if (this.revokedFlag) return
    this.notify(FRAME_REVOKED, { reason })
    this.revokedFlag = true
    this.options.port.removeEventListener("message", this.listener)
    try {
      this.options.port.close()
    } catch {
      // Already closed on the other side.
    }
  }

  private notify(method: string, params: unknown): void {
    this.post({ jsonrpc: JSONRPC, method, params })
  }

  private post(message: Record<string, unknown>): void {
    if (this.revokedFlag) return
    try {
      this.options.port.postMessage(message)
    } catch {
      // The frame is gone; the next revoke or unmount cleans up.
    }
  }

  private receive(data: unknown): void {
    if (this.revokedFlag || !isObject(data)) return
    const { method, id } = data
    // The host sends no requests, so a message without a method (a
    // response) has nothing to match.
    if (typeof method !== "string") return
    if (id === undefined || id === null) {
      if (method === FRAME_RESIZE && isObject(data.params)) {
        const height = data.params.height
        if (typeof height === "number" && Number.isFinite(height)) {
          this.options.onResize(height)
        }
      } else if (method === FRAME_WATCH_FILE_DRAG && isObject(data.params)) {
        const watch = data.params.watch
        if (typeof watch === "boolean") this.options.onWatchFileDrag?.(watch)
      }
      // Other notifications (`$/cancelRequest` included) need nothing.
      return
    }
    if (typeof id !== "string" && typeof id !== "number") return
    void this.forward(id, method, data.params)
  }

  private async forward(
    id: RpcId,
    method: string,
    params: unknown
  ): Promise<void> {
    let answer: Record<string, unknown>
    const mountCalls = this.options.mountCalls
    const windowCalls = this.options.windowCalls
    try {
      if (windowCalls && isFrameWindowMethod(method)) {
        // A window call: it acts on this window only, and not for a frame
        // of an activation that moved on.
        if (!this.options.isCurrent()) {
          this.revoke("deactivated")
          return
        }
        const value = await windowCalls(
          method,
          params,
          () => !this.revokedFlag && this.options.isCurrent(),
          this.options.ready.frameId
        )
        answer = { jsonrpc: JSONRPC, id, result: value ?? null }
      } else if (mountCalls && isMountFrameMethod(method)) {
        // A mount call: answered by the window that shows the panel, never
        // sent to the backend. It may change the file, so a frame of an
        // activation that moved on does not get to make it at all.
        if (!this.options.isCurrent()) {
          this.revoke("deactivated")
          return
        }
        const value = await mountCalls(method, params)
        answer = { jsonrpc: JSONRPC, id, result: value ?? null }
      } else {
        const outcome = await this.options.call({
          frameId: this.options.ready.frameId,
          method,
          params,
          context: this.options.panelContext(),
        })
        answer =
          outcome.kind === "ok"
            ? { jsonrpc: JSONRPC, id, result: outcome.value ?? null }
            : { jsonrpc: JSONRPC, id, error: outcome.error }
      }
    } catch (error) {
      answer = { jsonrpc: JSONRPC, id, error: commandFailure(error) }
    }
    if (this.revokedFlag) return
    if (!this.options.isCurrent()) {
      this.revoke("deactivated")
      return
    }
    this.post(answer)
  }
}
