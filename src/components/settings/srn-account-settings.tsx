"use client"

// Settings → SpaceRing account: this Codeg's own SpaceRing account — the
// desktop app's, or a codeg-server's — which SpaceRing's hosted relay uses.
// Not the status bar's entry on Codeg Web, which is each browser's own
// sign-in.
//
// Where the page is shown:
// - a desktop window: sign in in the system browser (as the status bar's
//   entry does — it is the same account);
// - a browser on a codeg-server: sign in in a new tab, which SpaceRing sends
//   back to `/srn-callback/` to finish;
// - inside a relay's Shell, or a remote workspace window: "manage it on the
//   computer" — a relay refuses every account route, and a remote window's
//   account would not be this computer's.
//
// The account is read when the page opens, again on `srn://account-changed`
// (desktop windows and web clients alike) and whenever the window comes back
// into focus.

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { Laptop, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  cancelSrnInstanceSignIn,
  checkSrnInstanceOnline,
  getSrnInstanceAccount,
  signOutSrnInstance,
} from "@/lib/api"
import { subscribe } from "@/lib/platform"
import {
  instanceSignInWay,
  reopenInstanceSignIn,
  startInstanceSignIn,
  type InstanceSignInWay,
} from "@/lib/srn-account/instance"
import { srnProblemOf, type SrnProblem } from "@/lib/srn-account/problems"
import {
  SRN_ACCOUNT_CHANGED_EVENT,
  asSrnAccountState,
} from "@/lib/srn-account/source"
import type { SrnAccountState } from "@/lib/srn-account/types"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"

type Action = "signIn" | "reopen" | "cancel" | "check" | "signOut"

const subscribeNothing = () => () => {}
/** Before hydration (the static export's prerender) nothing is known. */
const unknownWay = () => null

/** The account, read now and again whenever it may have changed. */
function useInstanceAccount() {
  const [state, setState] = useState<SrnAccountState | null>(null)
  const [readFailure, setReadFailure] = useState<SrnProblem | null>(null)
  // Only the latest read, or the latest action's answer, is applied.
  const seqRef = useRef(0)

  const apply = useCallback((next: SrnAccountState) => {
    seqRef.current += 1
    setState(next)
    setReadFailure(null)
  }, [])

  const refresh = useCallback(() => {
    const seq = ++seqRef.current
    getSrnInstanceAccount()
      .then((next) => {
        if (seq !== seqRef.current) return
        setState(asSrnAccountState(next))
        setReadFailure(null)
      })
      .catch((error: unknown) => {
        if (seq === seqRef.current) setReadFailure(srnProblemOf(error))
      })
  }, [])

  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    subscribe(SRN_ACCOUNT_CHANGED_EVENT, () => refresh())
      .then((off) => {
        if (disposed) off()
        else unsubscribe = off
      })
      .catch(() => {})
      .finally(() => {
        if (!disposed) refresh()
      })
    // A sign-in finished in another tab or the system browser: the event
    // says so, and coming back to this window reads it too.
    const onFocus = () => refresh()
    window.addEventListener("focus", onFocus)
    return () => {
      disposed = true
      unsubscribe?.()
      window.removeEventListener("focus", onFocus)
    }
  }, [refresh])

  return { state, readFailure, refresh, apply }
}

function ManageOnComputer() {
  const t = useTranslations("SrnInstanceAccount")
  return (
    <section
      role="note"
      className="flex items-start gap-3 rounded-xl border bg-card p-4"
    >
      <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
        <Laptop className="size-4" aria-hidden="true" />
      </span>
      <div className="min-w-0 space-y-1">
        <h2 className="text-sm font-semibold">{t("manageOnComputer.title")}</h2>
        <p className="text-xs leading-5 text-muted-foreground">
          {t("manageOnComputer.text")}
        </p>
      </div>
    </section>
  )
}

function AccountCard({
  way,
}: {
  way: Exclude<InstanceSignInWay, "elsewhere">
}) {
  const t = useTranslations("SrnInstanceAccount")
  const say = useSrnProblemText()
  const { state, readFailure, refresh, apply } = useInstanceAccount()
  const [busy, setBusy] = useState<Action | null>(null)
  const [failure, setFailure] = useState<SrnProblem | null>(null)

  /** One action at a time; its failure is said under the buttons. Called
   *  straight from the click: signing in on the web opens its tab first. */
  const run = (action: Action, call: () => Promise<SrnAccountState | null>) => {
    setBusy(action)
    setFailure(null)
    call()
      .then((next) => {
        if (next) apply(next)
        else refresh()
      })
      .catch((error: unknown) => {
        setFailure(srnProblemOf(error))
        refresh()
      })
      .finally(() => setBusy(null))
  }

  const signIn = () => run("signIn", startInstanceSignIn)
  const signOut = (expectedSrn?: number) =>
    run("signOut", async () => {
      const result = await signOutSrnInstance(expectedSrn)
      // Signed out here; SpaceRing did not confirm. Said, not failed.
      if (result.problem) setFailure(srnProblemOf(result.problem))
      return asSrnAccountState(result.state)
    })
  const checkAgain = () =>
    run("check", async () =>
      asSrnAccountState(await checkSrnInstanceOnline("user"))
    )

  const button = (
    action: Action,
    label: string,
    onClick: () => void,
    variant: "default" | "outline" = "outline"
  ) => (
    <Button
      key={action}
      size="sm"
      variant={variant}
      disabled={busy !== null}
      onClick={onClick}
    >
      {busy === action ? <Loader2 className="animate-spin" /> : null}
      {label}
    </Button>
  )

  let line: string
  let note: string | null = null
  let warn = false
  const actions: ReactNode[] = []

  if (state === null || state.status === "loading") {
    if (readFailure) {
      line = t("unreadable")
      note = say(readFailure)
      warn = true
      actions.push(button("check", t("actions.tryAgain"), refresh))
    } else {
      line = t("loading")
    }
  } else if (state.status === "signedOut") {
    line = t("signedOut")
    note = state.problem ? say(srnProblemOf(state.problem)) : t("signedOutHint")
    warn = Boolean(state.problem)
    actions.push(button("signIn", t("actions.signIn"), signIn, "default"))
  } else if (state.status === "pending") {
    line = state.completing
      ? t("completing")
      : way === "desktop"
        ? t("pendingDesktop")
        : t("pendingBrowser")
    if (state.problem) {
      note = say(srnProblemOf(state.problem))
      warn = true
    }
    actions.push(
      button("reopen", t("actions.openAgain"), () =>
        run("reopen", () => reopenInstanceSignIn(state))
      ),
      button("cancel", t("actions.cancel"), () =>
        run("cancel", cancelSrnInstanceSignIn)
      )
    )
  } else if (state.status === "signedIn") {
    const { account, online } = state
    line = account.name.trim() || t("srn", { srn: account.srn })
    if (state.relayScope === false) {
      note = t("needsScope")
      warn = true
      actions.push(
        button("signIn", t("actions.reauthorize"), signIn, "default")
      )
    } else if (online.status === "unconfirmed" && online.problem) {
      note = t("unconfirmed", { problem: say(srnProblemOf(online.problem)) })
      warn = true
    } else {
      note = t("srn", { srn: account.srn })
    }
    actions.push(
      button("check", t("actions.checkAgain"), checkAgain),
      button("signOut", t("actions.signOut"), () => signOut(account.srn))
    )
  } else if (state.status === "credentialUnreadable") {
    line = t("unreadable")
    note = say(srnProblemOf(state.problem))
    warn = true
    actions.push(
      button("check", t("actions.tryAgain"), checkAgain),
      button("signOut", t("actions.signOut"), () => signOut())
    )
  } else {
    // Codeg Web's own states; this account never answers them.
    line = t("unreadable")
  }

  return (
    <section className="space-y-3 rounded-xl border bg-card p-4">
      <div className="flex items-start gap-3">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-muted">
          <SrnRingIcon className="size-5" />
        </span>
        <div className="min-w-0 flex-1 space-y-1">
          <p className="truncate text-sm font-medium">{line}</p>
          {note ? (
            <p
              className={
                warn
                  ? "text-xs leading-5 text-amber-700 dark:text-amber-400"
                  : "text-xs leading-5 text-muted-foreground"
              }
            >
              {note}
            </p>
          ) : null}
        </div>
      </div>
      {actions.length > 0 ? (
        <div className="flex flex-wrap justify-end gap-2">{actions}</div>
      ) : null}
      {failure ? (
        <p role="alert" className="text-xs leading-5 text-destructive">
          {say(failure)}
        </p>
      ) : null}
    </section>
  )
}

export function SrnAccountSettings() {
  const t = useTranslations("SrnInstanceAccount")
  const way = useSyncExternalStore<InstanceSignInWay | null>(
    subscribeNothing,
    instanceSignInWay,
    unknownWay
  )

  return (
    <ScrollArea className="h-full">
      <div className="w-full space-y-4 p-3 md:p-4">
        <section className="space-y-1">
          <h1 className="text-sm font-semibold">{t("title")}</h1>
          <p className="text-xs text-muted-foreground">{t("description")}</p>
        </section>
        {way === "elsewhere" ? (
          <ManageOnComputer />
        ) : way ? (
          <AccountCard way={way} />
        ) : null}
      </div>
    </ScrollArea>
  )
}
