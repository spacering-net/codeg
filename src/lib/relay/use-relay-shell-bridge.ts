"use client"

// The app's standing link to the relay Shell around it, mounted once for the
// whole app. Outside a Shell it does nothing.
//
// Saying hello at start is what tells the Shell the app is ready: a cold start
// from a tapped notification holds the "open conversation" until then, and
// forwarding it to a frame that cannot hear it yet would lose it. The same
// start reads whether this device takes push, so the app's own notifications
// step aside for the events the push carries.

import { useEffect } from "react"

import { onTransportReady } from "@/lib/platform"

import { connectRelayShell, isRelayEmbedded } from "./embedded"
import { openConversationFromShell } from "./open-conversation"
import { refreshRelayPushStatus } from "./push-api"

export function useRelayShellBridge(): void {
  useEffect(() => {
    if (!isRelayEmbedded()) return
    let cancelled = false
    let stop: (() => void) | undefined

    void refreshRelayPushStatus()
    // Read again whenever the link to the Host is back: a start-up read that
    // failed leaves the status unknown, and it may have changed meanwhile.
    const offReady = onTransportReady(() => void refreshRelayPushStatus())
    connectRelayShell()
      .then((link) => {
        if (cancelled) return
        stop = link.onEvent((message) => {
          if (message.type === "open-conversation") {
            void openConversationFromShell(message.conversationId)
          }
        })
      })
      .catch((err: unknown) => {
        // The sockets and uploads that need the port report it themselves.
        console.warn("[relay] the Shell did not answer:", err)
      })

    return () => {
      cancelled = true
      offReady?.()
      stop?.()
    }
  }, [])
}

/** {@link useRelayShellBridge} as a component, for the root layout. */
export function RelayShellBridge(): null {
  useRelayShellBridge()
  return null
}
