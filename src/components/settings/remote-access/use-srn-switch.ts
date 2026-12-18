"use client"

// Turning SpaceRing's relay on and off, from its row and from the status
// card alike — and, signed out, signing in right here first.
//
// Turning it on the first time asks for a region (the dialog in
// `srn-region.tsx`, which then turns it on). Signing in is this Codeg's own
// SpaceRing account (the one the relay uses, not Codeg Web's per-browser
// sign-in): the system browser on the desktop, a new tab on a codeg-server.
// Once the relay status says the account is signed in, SpaceRing is turned
// on if that is what the sign-in was for. A sign-in that ends without an
// account (declined, expired) is said and forgotten.

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { toast } from "sonner"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"

import { getSrnInstanceAccount } from "@/lib/api"
import { subscribe } from "@/lib/platform"
import { setRelaySrnEnabled } from "@/lib/remote-access/api"
import type { RelayStatus } from "@/lib/remote-access/types"
import {
  reopenInstanceSignIn,
  startInstanceSignIn,
} from "@/lib/srn-account/instance"
import { srnProblemOf } from "@/lib/srn-account/problems"
import {
  asSrnAccountState,
  SRN_ACCOUNT_CHANGED_EVENT,
} from "@/lib/srn-account/source"
import type { SrnAccountState } from "@/lib/srn-account/types"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"

import { useLooseT } from "./parts"
import { isRegionUnsetError } from "./region-text"
import {
  relayCommandErrorMessage,
  srnEnableErrorMessage,
  srnLinkOf,
} from "./relay-text"

export interface SrnSwitchController {
  /** A switch call in flight. */
  busy: boolean
  /** A sign-in started here is waiting for the browser. */
  signingIn: boolean
  /** The region dialog is wanted (the page mounts it). */
  choosingRegion: boolean
  setChoosingRegion: (open: boolean) => void
  /** Turns SpaceRing on or off; on with no region chosen asks for one. */
  setEnabled: (enabled: boolean) => Promise<void>
  /**
   * Signs in (again — which also grants a missing relay scope), then turns
   * SpaceRing on unless `enable` is false. Call it straight from the click:
   * on the web the sign-in tab is opened inside it.
   */
  signIn: (enable?: boolean) => void
  /** Asks a browser signed in as a device for the access token, when the
   *  server wants it for these calls; render it once. */
  tokenDialog: ReactNode
}

export function useSrnSwitch(
  status: RelayStatus | null | undefined,
  refresh: () => Promise<void>
): SrnSwitchController {
  const lt = useLooseT()
  const say = useSrnProblemText()
  const [busy, setBusy] = useState(false)
  const [choosingRegion, setChoosingRegion] = useState(false)
  const [signingIn, setSigningIn] = useState(false)
  const tokenConfirm = useSharedTokenConfirm()
  const { run: confirmed } = tokenConfirm
  /** Turn SpaceRing on once the sign-in under way lands. */
  const enableAfterRef = useRef(false)
  /** The desktop's waiting sign-in, to open its page again on a second
   *  click rather than start another. */
  const pendingRef = useRef<SrnAccountState | null>(null)
  const aliveRef = useRef(true)
  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  const setEnabled = useCallback(
    async (enabled: boolean) => {
      // The first time on, a region is chosen first; the dialog turns it on.
      if (enabled && status?.srnRegion.selectedState === "unset") {
        setChoosingRegion(true)
        return
      }
      setBusy(true)
      try {
        await confirmed((...o) => setRelaySrnEnabled(enabled, ...o))
      } catch (e) {
        // The status read here may predate the region being forgotten.
        if (isSharedTokenCancel(e)) return
        if (enabled && isRegionUnsetError(e)) setChoosingRegion(true)
        else if (enabled) toast.error(srnEnableErrorMessage(e, lt))
        else toast.error(relayCommandErrorMessage(e, lt))
      } finally {
        if (aliveRef.current) setBusy(false)
        void refresh()
      }
    },
    [status, refresh, lt, confirmed]
  )

  const endSignIn = useCallback(() => {
    enableAfterRef.current = false
    pendingRef.current = null
    setSigningIn(false)
  }, [])

  const signIn = useCallback(
    (enable = true) => {
      enableAfterRef.current = enable
      setSigningIn(true)
      const pending = pendingRef.current
      const call =
        pending?.status === "pending"
          ? reopenInstanceSignIn(pending)
          : confirmed((...o) => startInstanceSignIn(...o))
      call
        .then((next) => {
          if (next) pendingRef.current = next
        })
        .catch((error: unknown) => {
          if (!aliveRef.current) return
          endSignIn()
          if (isSharedTokenCancel(error)) return
          toast.error(say(srnProblemOf(error)))
        })
    },
    [endSignIn, say, confirmed]
  )

  // While a sign-in waits: every change of the account re-reads the relay
  // status (which says when it is signed in), and an account that came back
  // signed out ends the wait, saying why.
  useEffect(() => {
    if (!signingIn) return
    let disposed = false
    let unsubscribe: (() => void) | undefined
    subscribe(SRN_ACCOUNT_CHANGED_EVENT, () => {
      void refresh()
      getSrnInstanceAccount()
        .then(asSrnAccountState)
        .then((state) => {
          if (disposed) return
          if (state.status === "pending") {
            pendingRef.current = state
          } else if (
            state.status === "signedOut" ||
            state.status === "credentialUnreadable"
          ) {
            endSignIn()
            if (state.problem) toast.error(say(srnProblemOf(state.problem)))
          } else if (
            state.status === "signedIn" &&
            state.relayScope === false
          ) {
            // A re-authorization that expired or failed puts the old sign-in
            // (still without the relay) back: end the wait, so the next click
            // starts afresh instead of reopening the dead request. The row
            // keeps offering the fix.
            endSignIn()
          }
        })
        .catch(() => {})
    })
      .then((off) => {
        if (disposed) off()
        else unsubscribe = off
      })
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [signingIn, refresh, endSignIn, say])

  // Signed in: the wait is over, and SpaceRing goes on if it was wanted.
  const signedIn = Boolean(status?.srn.signedIn && !status.srn.needsScope)
  const linkEnabled = srnLinkOf(status)?.enabled ?? false
  useEffect(() => {
    if (!signingIn || !signedIn) return
    const enable = enableAfterRef.current && !linkEnabled
    // Ends a wait the relay status just answered.
    // eslint-disable-next-line react-hooks/set-state-in-effect -- follows the relay status
    endSignIn()
    if (enable) void setEnabled(true)
  }, [signingIn, signedIn, linkEnabled, endSignIn, setEnabled])

  return {
    busy,
    signingIn,
    choosingRegion,
    setChoosingRegion,
    setEnabled,
    signIn,
    tokenDialog: tokenConfirm.dialog,
  }
}
