/**
 * What another window asks the workspace to open: the settings window's "new
 * conversation with this agent", "open the assistants page".
 *
 * - Asked from the page the workspace is in (the phone UI): opened there.
 * - Desktop: a command brings the workspace window the asking one was opened
 *   from to the front and sends it an event.
 * - Web: an open workspace tab is told over a BroadcastChannel and answers;
 *   when none answers, a new one opens with the request in its address.
 */

import { homeRoute } from "@/lib/mobile-ui"
import { openAppPath } from "@/lib/relay/open-app-path"
import { getShellTransport, isDesktop } from "@/lib/transport"

/** How long an open workspace tab has to answer. */
const ANSWER_MS = 600

type ChannelMessage =
  | { type: "open"; value: string; id: string }
  | { type: "taken"; id: string }

interface WorkspaceRequestSpec<T extends string> {
  /** The web's BroadcastChannel. */
  channel: string
  /** The desktop's command, and the event it sends the workspace. */
  command: string
  event: string
  /** The value's name in both. */
  field: string
  /** The value's name in the address of a new workspace tab. */
  param: string
  /** The value asked for, `null` for one there is nothing to open for. */
  accept: (value: unknown) => T | null
}

export interface WorkspaceRequest<T extends string> {
  send: (value: T) => Promise<void>
  /** In a workspace: the value its address asks for, taken out of it. */
  takeFromAddress: () => T | null
  /** In a workspace: takes the requests until the returned function runs. */
  listen: (onAsked: (value: T) => void) => () => void
}

export function workspaceRequest<T extends string>({
  channel: channelName,
  command,
  event,
  field,
  param,
  accept,
}: WorkspaceRequestSpec<T>): WorkspaceRequest<T> {
  /** The workspace in this very page. */
  let here: ((value: T) => void) | null = null

  const askOtherTabs = (value: T) =>
    new Promise<boolean>((resolve) => {
      const id = `${Date.now()}-${Math.random().toString(36).slice(2)}`
      const channel = new BroadcastChannel(channelName)
      const timer = setTimeout(() => {
        channel.close()
        resolve(false)
      }, ANSWER_MS)
      channel.onmessage = (e: MessageEvent<ChannelMessage>) => {
        if (e.data?.type === "taken" && e.data.id === id) {
          clearTimeout(timer)
          channel.close()
          resolve(true)
        }
      }
      channel.postMessage({ type: "open", value, id } satisfies ChannelMessage)
    })

  return {
    async send(value) {
      if (here) {
        here(value)
        return
      }
      if (isDesktop()) {
        await getShellTransport().call(command, { [field]: value })
        return
      }
      const taken =
        typeof BroadcastChannel !== "undefined" && (await askOtherTabs(value))
      if (!taken) {
        openAppPath(
          `${homeRoute()}?${param}=${encodeURIComponent(value)}`,
          "_blank"
        )
      }
    },

    takeFromAddress() {
      const params = new URLSearchParams(window.location.search)
      const asked = params.get(param)
      if (asked === null) return null
      params.delete(param)
      const rest = params.toString()
      window.history.replaceState(
        window.history.state,
        "",
        `${window.location.pathname}${rest ? `?${rest}` : ""}${window.location.hash}`
      )
      return accept(asked)
    },

    listen(onAsked) {
      const disposers: Array<() => void> = []
      let cancelled = false
      here = onAsked
      if (isDesktop()) {
        void getShellTransport()
          .subscribe<Record<string, unknown>>(event, (payload) => {
            const value = accept(payload?.[field])
            if (value) onAsked(value)
          })
          .then((off) => {
            if (cancelled) off()
            else disposers.push(off)
          })
          .catch(() => {})
      } else if (typeof BroadcastChannel !== "undefined") {
        const channel = new BroadcastChannel(channelName)
        channel.onmessage = (e: MessageEvent<ChannelMessage>) => {
          if (e.data?.type !== "open") return
          const value = accept(e.data.value)
          if (!value) return
          channel.postMessage({
            type: "taken",
            id: e.data.id,
          } satisfies ChannelMessage)
          onAsked(value)
          window.focus()
        }
        disposers.push(() => channel.close())
      }
      return () => {
        cancelled = true
        if (here === onAsked) here = null
        for (const off of disposers) off()
      }
    },
  }
}
