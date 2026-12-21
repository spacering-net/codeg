"use client"

// Where SpaceRing sends the browser back after a codeg-server sign-in
// (Settings → SpaceRing account): `/srn-callback/#code=…&state=…`. The code
// and state are in the fragment, which never reaches a server log or a
// Referer. This page takes them off the address at once, hands them to the
// server it is served by — with this browser's own credential for it, as any
// API call — and says how it ended. The server accepts them only for the
// sign-in it is waiting for, once.
//
// Its "back" leads to where the sign-in started: Settings → System, or the
// phone UI's settings tab (`lib/srn-account/return-to.ts`). It does not go
// there by itself.
//
// A static page: no cookie, nothing that needs HTTPS, so a server reached
// over plain HTTP on a local network address signs in the same way.

import { useEffect, useRef, useState } from "react"
import { CircleAlert, CircleCheck, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
  type SharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import { completeSrnInstanceLogin } from "@/lib/api"
import { parseSrnCallbackFragment } from "@/lib/srn-account/callback-fragment"
import { srnProblemOf, type SrnProblem } from "@/lib/srn-account/problems"
import { takeSignInReturnPath } from "@/lib/srn-account/return-to"
import { asSrnAccountState } from "@/lib/srn-account/source"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"

type Outcome =
  | { kind: "working" }
  | { kind: "signedIn"; name: string }
  | { kind: "declined" }
  | { kind: "invalid" }
  /** This browser is signed in as a device, and the access token that
   *  completing the sign-in takes was not given. */
  | { kind: "needsToken" }
  | { kind: "failed"; problem: SrnProblem }

/** Reads the fragment, clears it, and completes the sign-in it holds —
 *  confirmed with the access token when this browser is a device. */
async function finish(
  hash: string,
  confirm: SharedTokenConfirm["run"]
): Promise<Outcome> {
  const found = parseSrnCallbackFragment(hash)
  if (found.kind !== "code") return { kind: found.kind }
  try {
    const state = asSrnAccountState(
      await confirm((...o) =>
        completeSrnInstanceLogin(found.code, found.state, ...o)
      )
    )
    if (state.status !== "signedIn") {
      return {
        kind: "failed",
        problem: srnProblemOf(new Error(`The account is ${state.status}`)),
      }
    }
    const { account } = state
    return { kind: "signedIn", name: account.name.trim() || `${account.srn}` }
  } catch (error) {
    if (isSharedTokenCancel(error)) return { kind: "needsToken" }
    return { kind: "failed", problem: srnProblemOf(error) }
  }
}

export default function SrnCallbackPage() {
  const t = useTranslations("SrnCallback")
  const say = useSrnProblemText()
  const [outcome, setOutcome] = useState<Outcome>({ kind: "working" })
  const startedRef = useRef(false)
  const { run: confirm, dialog: tokenDialog } = useSharedTokenConfirm()

  useEffect(() => {
    document.title = `${t("documentTitle")} - codeg`
  }, [t])

  useEffect(() => {
    // Once per load: development runs an effect twice, and the fragment is
    // gone after the first.
    if (startedRef.current) return
    startedRef.current = true
    const hash = window.location.hash
    // Off the address before anything else: out of the history, and out of
    // whatever copies or shares the address.
    window.history.replaceState(
      window.history.state,
      "",
      `${window.location.pathname}${window.location.search}`
    )
    void finish(hash, confirm).then(setOutcome)
  }, [confirm])

  const { icon, title, detail } = (() => {
    switch (outcome.kind) {
      case "working":
        return {
          icon: <Loader2 className="size-5 animate-spin text-primary" />,
          title: t("working"),
          detail: null,
        }
      case "signedIn":
        return {
          icon: <CircleCheck className="size-5 text-emerald-600" />,
          title: t("success", { name: outcome.name }),
          detail: t("successHint"),
        }
      case "declined":
        return {
          icon: <CircleAlert className="size-5 text-amber-600" />,
          title: t("declined"),
          detail: null,
        }
      case "invalid":
        return {
          icon: <CircleAlert className="size-5 text-amber-600" />,
          title: t("invalid"),
          detail: null,
        }
      case "needsToken":
        return {
          icon: <CircleAlert className="size-5 text-amber-600" />,
          title: t("failed"),
          detail: t("needsAccessToken"),
        }
      case "failed":
        return {
          icon: <CircleAlert className="size-5 text-red-600" />,
          title: t("failed"),
          detail: say(outcome.problem),
        }
    }
  })()

  return (
    <main className="flex min-h-svh items-center justify-center bg-background p-6">
      <section
        aria-live="polite"
        className="w-full max-w-sm space-y-4 rounded-xl border bg-card p-6 text-center"
      >
        <div className="flex items-center justify-center gap-3">
          <SrnRingIcon className="size-6 text-foreground" />
          {icon}
        </div>
        <h1 className="text-sm font-semibold">{title}</h1>
        {detail ? (
          <p className="text-xs leading-5 text-muted-foreground">{detail}</p>
        ) : null}
        {outcome.kind === "working" ? null : (
          <Button
            variant="outline"
            size="sm"
            onClick={() => window.location.assign(takeSignInReturnPath())}
          >
            {t("backToSettings")}
          </Button>
        )}
      </section>
      {tokenDialog}
    </main>
  )
}
