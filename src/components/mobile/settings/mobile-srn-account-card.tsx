"use client"

// The SpaceRing account at the top of the phone UI's settings tab: this
// computer's own account (the one Settings → System manages), not the
// browser's own Codeg Web sign-in.
//
// The server says, with the account's summary (`srn_account_summary`, the
// one account route a relay lets through), where this page may manage it
// (`manage`):
//
// - `here` / `withAccessToken` — a browser on codeg-server's direct access:
//   the same card as Settings → System, compact. Signing in and out work;
//   a browser signed in as a device confirms them with the access token.
// - `onComputer` — through a relay, on the desktop app's web service (its
//   sign-in opens the computer's own browser), or with no account: read
//   only — who, whether SpaceRing confirmed it — and "manage it on the
//   computer".
//
// This page adds one rule of its own: through a relay, or inside the Codeg
// app (which opens no tab to sign in in), it is read only whatever the
// server says. The summary is read again on `srn://account-changed`, which
// relayed sockets get too, once a lost connection is back, and whenever the
// window comes back into focus or the tab into view. What was read last stays up meanwhile: "loading" is only
// for an account this phone knows nothing of (`kept-srn-account.ts`).

import {
  useCallback,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { CircleAlert, CircleCheck, Laptop, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  Avatar,
  Head,
  InstanceAccountCard,
  OK_TEXT,
  RingBox,
  Title,
  WARN_TEXT,
  displayNameOf,
  useAccountReads,
} from "@/components/settings/srn-account-card"
import { Button } from "@/components/ui/button"
import { srnAccountSummary } from "@/lib/api"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { instanceSignInWay } from "@/lib/srn-account/instance"
import { srnProblemOf, type SrnProblem } from "@/lib/srn-account/problems"
import type {
  SrnAccountState,
  SrnAccountSummary,
} from "@/lib/srn-account/types"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"
import { webSrnAccount } from "@/lib/srn-account/web-source"
import { isNativeShell } from "@/lib/transport/detect"
import { cn } from "@/lib/utils"

import { keepSrnAccount, keptSrnAccount } from "./kept-srn-account"

/** How this page could manage the account, before the server has a say:
 *  `readOnly` through a relay, in the Codeg app, or wherever a sign-in
 *  cannot come back to this page. */
type PhoneWay = "desktop" | "browser" | "readOnly"

function phoneWay(): PhoneWay {
  if (isReachedThroughRelay() || isNativeShell()) return "readOnly"
  const way = instanceSignInWay()
  return way === "elsewhere" ? "readOnly" : way
}

const subscribeNothing = () => () => {}
/** Before hydration (the static export's prerender) nothing is known. */
const unknownWay = () => null

/** The phone's card frame (`mobile-settings-screen.tsx`). */
const CARD = "overflow-hidden rounded-xl border border-border/60 bg-card"

/** The summary, read now and again whenever the account may have changed. */
function useAccountSummary() {
  const [summary, setSummary] = useState<SrnAccountSummary | null>(
    keptSrnAccount
  )
  const [failure, setFailure] = useState<SrnProblem | null>(null)
  // Only the latest read is applied.
  const seqRef = useRef(0)

  const refresh = useCallback(() => {
    const seq = ++seqRef.current
    srnAccountSummary()
      .then((next) => {
        if (seq !== seqRef.current) return
        setSummary(next)
        keepSrnAccount(next)
        setFailure(null)
      })
      .catch((error: unknown) => {
        if (seq === seqRef.current) setFailure(srnProblemOf(error))
      })
  }, [])

  useAccountReads(refresh)

  return { summary, failure, refresh }
}

/** Who is signed in, and that the account is the computer's business. */
function ReadOnlyCard({
  summary,
  failure,
  refresh,
}: {
  summary: SrnAccountSummary | null
  failure: SrnProblem | null
  refresh: () => void
}) {
  const t = useTranslations("SrnInstanceAccount")
  const say = useSrnProblemText()
  const ring = <RingBox />
  const status = summary?.status ?? "loading"

  let head: ReactNode
  if (failure && summary === null) {
    head = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={
          <span className={cn("flex min-w-0 items-start gap-1", WARN_TEXT)}>
            <CircleAlert
              className="mt-[3px] size-3 shrink-0"
              aria-hidden="true"
            />
            <span>{say(failure)}</span>
          </span>
        }
        controls={
          <Button
            size="sm"
            variant="outline"
            className="h-11"
            onClick={refresh}
          >
            {t("actions.tryAgain")}
          </Button>
        }
      />
    )
  } else if (summary?.status === "signedIn" && summary.account) {
    const { account, online } = summary
    let onlineLine: ReactNode = null
    if (online?.checking) {
      onlineLine = (
        <span className="flex items-center gap-1">
          <Loader2 className="size-3 animate-spin" aria-hidden="true" />
          {t("online.checking")}
        </span>
      )
    } else if (online?.status === "confirmed") {
      onlineLine = (
        <span className={cn("flex items-center gap-1", OK_TEXT)}>
          <CircleCheck className="size-3" aria-hidden="true" />
          {t("online.confirmed")}
        </span>
      )
    } else if (online?.status === "unconfirmed") {
      onlineLine = (
        <span className={cn("flex min-w-0 items-center gap-1", WARN_TEXT)}>
          <CircleAlert className="size-3 shrink-0" aria-hidden="true" />
          {t("online.unconfirmedPlain")}
        </span>
      )
    }
    head = (
      <Head
        glyph={<Avatar account={account} fetch={webSrnAccount.avatar} />}
        title={
          <span className="truncate text-[15px] leading-5 font-semibold">
            {displayNameOf(account)}
          </span>
        }
        line={
          <>
            <span className="tabular-nums">
              {t("srn", { srn: String(account.srn) })}
            </span>
            {onlineLine ? (
              <>
                <span aria-hidden="true">·</span>
                {onlineLine}
              </>
            ) : null}
          </>
        }
      />
    )
  } else if (status === "loading") {
    head = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={
          <>
            <Loader2 className="size-3 animate-spin" aria-hidden="true" />
            {t("loading")}
          </>
        }
      />
    )
  } else if (status === "pending") {
    head = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={t("readOnly.pending")}
      />
    )
  } else if (status === "credentialUnreadable") {
    head = (
      <Head
        glyph={ring}
        title={<Title>{t("unreadable")}</Title>}
        line={t("readOnly.unreadable")}
      />
    )
  } else {
    head = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={t("readOnly.signedOut")}
      />
    )
  }

  return (
    <section
      className={CARD}
      aria-label={t("title")}
      data-testid="srn-account-card"
      data-srn-manage={summary ? "readOnly" : undefined}
      data-srn-status={status}
    >
      {head}
      {/* Not before the server has said: this page may yet manage it. */}
      {summary ? (
        <p className="flex items-center gap-1.5 border-t border-border/50 px-4 py-2.5 text-xs text-muted-foreground">
          <Laptop className="size-3.5 shrink-0" aria-hidden="true" />
          {t("readOnly.manageOnComputer")}
        </p>
      ) : null}
    </section>
  )
}

/** The summary as the managing card's first state, so that it does not start
 *  at "loading" over what is already known. Null for the statuses that need
 *  what a summary leaves out (a pending sign-in's page, a problem). */
function stateOfSummary(summary: SrnAccountSummary): SrnAccountState | null {
  if (summary.status === "signedOut") return { status: "signedOut" }
  if (summary.status !== "signedIn" || !summary.account) return null
  return {
    status: "signedIn",
    account: summary.account,
    online: {
      status: summary.online?.status ?? "unchecked",
      checking: summary.online?.checking ?? false,
      checkedAt: null,
      confirmedAt: null,
      problem: null,
    },
  }
}

/** A page that could manage the account: the server decides. */
function SummaryCard({ canManage }: { canManage: boolean }) {
  const { summary, failure, refresh } = useAccountSummary()
  if (canManage && summary && summary.manage !== "onComputer") {
    return (
      <InstanceAccountCard
        way="browser"
        variant="phone"
        initial={stateOfSummary(summary)}
      />
    )
  }
  return <ReadOnlyCard summary={summary} failure={failure} refresh={refresh} />
}

/** This computer's SpaceRing account, at the top of the settings tab. */
export function MobileSrnAccountCard() {
  const way = useSyncExternalStore<PhoneWay | null>(
    subscribeNothing,
    phoneWay,
    unknownWay
  )
  if (way === null) return null
  // A desktop window never shows the phone UI; were it to, the account is
  // its own, managed as Settings → System does.
  if (way === "desktop") {
    return <InstanceAccountCard way="desktop" variant="phone" />
  }
  return <SummaryCard canManage={way === "browser"} />
}
