"use client"

// The SpaceRing account card at the top of Settings → System: this Codeg's
// own SpaceRing account — the desktop app's, or a codeg-server's — which
// SpaceRing's hosted relay uses. Not the status bar's entry on Codeg Web,
// which is each browser's own sign-in.
//
// Where the card is shown:
// - a desktop window: sign in in the system browser (as the status bar's
//   entry does — it is the same account);
// - a browser on a codeg-server: sign in in a new tab, which SpaceRing sends
//   back to `/srn-callback/` to finish;
// - inside a relay's Shell, or a remote workspace window: "manage it on the
//   computer" — a relay refuses every account route, and a remote window's
//   account would not be this computer's.
//
// The account is read when the card mounts, again on `srn://account-changed`
// (desktop windows and web clients alike), once a lost connection is back, and
// whenever the window comes back into focus or, kept hidden on the phone, into
// view. Everything the account has to say sits in the card's own lines; a
// command that fails says why in a toast, so the card keeps one shape.
//
// Whatever changes the account — signing in, ending a sign-in under way,
// signing out — is confirmed with the access token in a browser signed in as
// a direct-access device (the server refuses the device's own token).
//
// The phone UI's settings tab shows the same card, compact
// (`InstanceAccountCard` with `variant="phone"`, from
// `mobile/settings/mobile-srn-account-card.tsx`).

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from "react"
import {
  ArrowUpRight,
  CircleAlert,
  CircleCheck,
  Gauge,
  Laptop,
  Loader2,
  Lock,
  LogOut,
  MoreHorizontal,
  RadioTower,
  RotateCw,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { useSrnSignOutConfirm } from "@/components/remote-access/srn-sign-out-confirm"
import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import {
  cancelSrnInstanceSignIn,
  checkSrnInstanceOnline,
  getSrnInstanceAccount,
  signOutSrnInstance,
} from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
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
  desktopSrnAccount,
  type SrnAccountSource,
} from "@/lib/srn-account/source"
import type { SrnAccountState, SrnIdentity } from "@/lib/srn-account/types"
import { useSrnAvatar } from "@/lib/srn-account/use-srn-avatar"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"
import { webSrnAccount } from "@/lib/srn-account/web-source"
import { cn } from "@/lib/utils"

type Action = "signIn" | "reopen" | "cancel" | "check" | "signOut" | "console"
export type InstanceAccountWay = Exclude<InstanceSignInWay, "elsewhere">
type Way = InstanceAccountWay
/** Where the card sits: Settings → System, or the top of the phone UI's
 *  settings tab (no list of what signing in brings, touch-sized controls,
 *  the phone's card frame). */
export type InstanceAccountVariant = "settings" | "phone"

const subscribeNothing = () => () => {}
/** Before hydration (the static export's prerender) nothing is known. */
const unknownWay = () => null

/** The card's frame: the same container as the System page's other cards. */
const CARD = "rounded-xl border bg-card"
/** …and as the phone UI's settings tab frames its cards. */
const PHONE_CARD = "rounded-xl border border-border/60 bg-card"
export const OK_TEXT = "text-emerald-700 dark:text-emerald-400"
export const WARN_TEXT = "text-amber-700 dark:text-amber-400"

/** Where the avatar's bytes and the console's page come from: the desktop
 *  app's own commands, or the server's routes and a new tab. */
function pagesOf(way: Way): Pick<SrnAccountSource, "avatar" | "openConsole"> {
  return way === "desktop" ? desktopSrnAccount : webSrnAccount
}

/** Calls `refresh` now and again whenever the account may have changed. */
export function useAccountReads(refresh: () => void) {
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
    // While the connection was down a read may have failed, and a change
    // gone unheard.
    const offReconnect = onTransportReconnect(() => refresh())
    return () => {
      disposed = true
      unsubscribe?.()
      offReconnect?.()
      window.removeEventListener("focus", onFocus)
    }
  }, [refresh])

  // Kept, hidden, behind another of the phone's tabs: read again when it is
  // back, over what it still shows.
  const hidden = useOverlayHostHidden()
  const wasHidden = useRef(hidden)
  useEffect(() => {
    if (wasHidden.current && !hidden) refresh()
    wasHidden.current = hidden
  }, [hidden, refresh])
}

/** The account, read now and again whenever it may have changed; until the
 *  first answer, `initial`. */
function useInstanceAccount(initial: SrnAccountState | null) {
  const [state, setState] = useState<SrnAccountState | null>(initial)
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

  useAccountReads(refresh)

  return { state, readFailure, refresh, apply }
}

/** What the account is shown as: its name, or its number when it has none. */
export function displayNameOf(account: SrnIdentity): string {
  return account.name.trim() || `SRN ${account.srn}`
}

/** The first letter or digit of the name, for when there is no picture. */
function initialOf(name: string): string {
  return (
    [...name].find((char) => /[\p{L}\p{N}]/u.test(char)) ?? "?"
  ).toLocaleUpperCase()
}

/** A problem's sentence inside a status line's parentheses: without its own
 *  closing stop. */
function clauseOf(sentence: string): string {
  return sentence.trim().replace(/[。．.!！]+$/u, "")
}

export function Avatar({
  account,
  fetch,
}: {
  account: SrnIdentity
  fetch: SrnAccountSource["avatar"]
}) {
  // Each read of the account is a new object: one that failed to load its
  // picture tries again with the next.
  const src = useSrnAvatar(account.avatarPath, fetch, account)
  // Bytes that are an image type but not a decodable image: the initial.
  const [broken, setBroken] = useState<string | null>(null)
  const shown = src && src !== broken ? src : null
  return (
    <span
      aria-hidden="true"
      data-srn-avatar={shown ? "image" : "initial"}
      className="flex size-11 shrink-0 items-center justify-center overflow-hidden rounded-full bg-primary/15 text-[17px] leading-none font-semibold text-primary select-none"
    >
      {shown ? (
        // A blob URL minted from proxied bytes: nothing for next/image to
        // optimise, and no network address at all.
        // eslint-disable-next-line @next/next/no-img-element
        <img
          src={shown}
          alt=""
          className="size-full object-cover"
          onError={() => setBroken(shown)}
        />
      ) : (
        initialOf(displayNameOf(account))
      )}
    </span>
  )
}

/** SpaceRing's ring where a picture would be, when nobody is signed in. */
export function RingBox() {
  return (
    <span className="flex size-11 shrink-0 items-center justify-center rounded-full bg-muted text-foreground/70">
      <SrnRingIcon className="size-[26px]" />
    </span>
  )
}

/**
 * The card's one row: the picture, the words, and the controls on the end
 * edge — which drop under the words, still on the end edge, where the page is
 * too narrow for both.
 */
export function Head({
  glyph,
  title,
  line,
  controls,
}: {
  glyph: ReactNode
  title: ReactNode
  line: ReactNode
  controls?: ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-x-3.5 gap-y-3 p-4">
      <div className="flex min-w-0 flex-1 basis-60 items-center gap-3.5">
        {glyph}
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-2">{title}</div>
          <div className="mt-0.5 flex flex-wrap items-center gap-x-1.5 text-xs leading-[18px] text-muted-foreground">
            {line}
          </div>
        </div>
      </div>
      {controls ? (
        <div className="ms-auto flex shrink-0 items-center gap-2">
          {controls}
        </div>
      ) : null}
    </div>
  )
}

export function Title({ children }: { children: ReactNode }) {
  return <h2 className="truncate text-sm font-semibold">{children}</h2>
}

function ManageOnComputer() {
  const t = useTranslations("SrnInstanceAccount")
  return (
    <section
      role="note"
      className={cn(CARD, "flex items-start gap-3 p-4")}
      data-testid="srn-account-card"
    >
      <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-muted text-muted-foreground">
        <Laptop className="size-[18px]" aria-hidden="true" />
      </span>
      <div className="min-w-0 space-y-0.5">
        <h2 className="text-sm font-semibold">{t("manageOnComputer.title")}</h2>
        <p className="text-xs leading-5 text-muted-foreground">
          {t("manageOnComputer.text")}
        </p>
      </div>
    </section>
  )
}

const FEATURES: ReadonlyArray<{
  key: "relay" | "encrypted" | "regions"
  icon: ComponentType<{ className?: string }>
}> = [
  { key: "relay", icon: RadioTower },
  { key: "encrypted", icon: Lock },
  { key: "regions", icon: Gauge },
]

/** What signing in brings, in three cells under the signed-out row. */
function Features() {
  const t = useTranslations("SrnInstanceAccount.features")
  return (
    <div className="grid divide-y border-t sm:grid-cols-3 sm:divide-x sm:divide-y-0">
      {FEATURES.map(({ key, icon: Icon }) => (
        <div key={key} className="px-4 py-3">
          <p className="flex items-center gap-1.5 text-xs font-semibold">
            <Icon className="size-3.5 shrink-0" aria-hidden="true" />
            {t(`${key}.title`)}
          </p>
          <p className="mt-[3px] text-[11px] leading-[1.55] text-muted-foreground">
            {t(`${key}.text`)}
          </p>
        </div>
      ))}
    </div>
  )
}

/** The card that manages the account from this page, `way` saying how a
 *  sign-in comes back here. */
export function InstanceAccountCard({
  way,
  variant = "settings",
  initial = null,
}: {
  way: Way
  variant?: InstanceAccountVariant
  /** What is known of the account already, shown until it has been read. */
  initial?: SrnAccountState | null
}) {
  const t = useTranslations("SrnInstanceAccount")
  const phone = variant === "phone"
  /** A phone's controls are a finger's size. */
  const touch = phone ? "h-11" : undefined
  const say = useSrnProblemText()
  const { state, readFailure, refresh, apply } = useInstanceAccount(initial)
  const [busy, setBusy] = useState<Action | null>(null)
  const pages = pagesOf(way)
  // The menu and the dialogs portal to the page's body, where hiding the
  // card does not reach: not drawn while it is hidden. A question asked in a
  // dialog waits there for the card to be back.
  const hidden = useOverlayHostHidden()

  /** One action at a time; its failure is said in a toast. Called straight
   *  from the click: signing in on the web opens its tab first. */
  const run = (action: Action, call: () => Promise<SrnAccountState | null>) => {
    setBusy(action)
    call()
      .then((next) => {
        if (next) apply(next)
        else refresh()
      })
      .catch((error: unknown) => {
        // Asked for the access token and closed: nothing went wrong.
        if (!isSharedTokenCancel(error)) toast.error(say(srnProblemOf(error)))
        refresh()
      })
      .finally(() => setBusy(null))
  }

  // A browser signed in as a device confirms with the access token.
  const tokenConfirm = useSharedTokenConfirm()
  const signIn = () =>
    run("signIn", () => tokenConfirm.run((...o) => startInstanceSignIn(...o)))
  const cancel = () =>
    run("cancel", () =>
      tokenConfirm.run((...o) => cancelSrnInstanceSignIn(...o))
    )
  // Signing out cuts SpaceRing's relay too: asked first while it is on.
  const signOutConfirm = useSrnSignOutConfirm()
  const signOut = (expectedSrn?: number) =>
    signOutConfirm.request(() =>
      run("signOut", async () => {
        const result = await tokenConfirm.run((...o) =>
          signOutSrnInstance(expectedSrn, ...o)
        )
        // Signed out here; SpaceRing did not confirm. Said, not failed.
        if (result.problem) toast.warning(say(srnProblemOf(result.problem)))
        return asSrnAccountState(result.state)
      })
    )
  const checkAgain = () =>
    run("check", async () =>
      asSrnAccountState(await checkSrnInstanceOnline("user"))
    )
  // Opens a page and changes nothing: no state to apply, nothing to re-read.
  // Asked for inside the click — on the web the new tab has to open in it.
  const openConsole = () => {
    setBusy("console")
    pages
      .openConsole()
      .catch((error: unknown) => toast.error(say(srnProblemOf(error))))
      .finally(() => setBusy(null))
  }

  const working = busy !== null
  const spinner = (action: Action) =>
    busy === action ? <Loader2 className="animate-spin" /> : null

  const ring = <RingBox />
  const warnLine = (text: string) => (
    <span className={cn("flex min-w-0 items-start gap-1", WARN_TEXT)}>
      <CircleAlert className="mt-[3px] size-3 shrink-0" aria-hidden="true" />
      <span>{text}</span>
    </span>
  )

  let body: ReactNode
  let features = false

  if (state === null || state.status === "loading") {
    body = readFailure ? (
      <Head
        glyph={ring}
        title={<Title>{t("unreadable")}</Title>}
        line={warnLine(say(readFailure))}
        controls={
          <Button
            size="sm"
            variant="outline"
            className={touch}
            onClick={refresh}
          >
            {t("actions.tryAgain")}
          </Button>
        }
      />
    ) : (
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
  } else if (state.status === "signedOut") {
    // The phone's card is a row at the top of a list: one line says it.
    features = !phone
    body = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={
          state.problem
            ? warnLine(say(srnProblemOf(state.problem)))
            : t("signedOutText")
        }
        controls={
          <Button disabled={working} className={touch} onClick={signIn}>
            {spinner("signIn")}
            {t("actions.signIn")}
          </Button>
        }
      />
    )
  } else if (state.status === "pending") {
    const variant = way === "desktop" ? "desktop" : "browser"
    body = (
      <Head
        glyph={ring}
        title={
          <Title>
            {state.completing
              ? t("pending.completing")
              : t(`pending.${variant}.title`)}
          </Title>
        }
        line={
          state.problem
            ? warnLine(say(srnProblemOf(state.problem)))
            : t(`pending.${variant}.text`)
        }
        controls={
          <>
            <span className="me-1 flex items-center gap-1.5 text-xs text-muted-foreground">
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
              {t("pending.waiting")}
            </span>
            <Button
              size="sm"
              variant="outline"
              className={touch}
              disabled={working}
              onClick={() => run("reopen", () => reopenInstanceSignIn(state))}
            >
              {spinner("reopen")}
              {t("actions.openAgain")}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className={touch}
              disabled={working}
              onClick={cancel}
            >
              {spinner("cancel")}
              {t("actions.cancel")}
            </Button>
          </>
        }
      />
    )
  } else if (state.status === "signedIn") {
    const { account, online } = state
    const checking = busy === "check" || online.checking
    let status: ReactNode = null
    if (checking) {
      status = (
        <span className="flex items-center gap-1">
          <Loader2 className="size-3 animate-spin" aria-hidden="true" />
          {t("online.checking")}
        </span>
      )
    } else if (online.status === "confirmed") {
      status = (
        <span className={cn("flex items-center gap-1", OK_TEXT)}>
          <CircleCheck className="size-3" aria-hidden="true" />
          {t("online.confirmed")}
        </span>
      )
    } else if (online.status === "unconfirmed") {
      const reason = online.problem ? say(srnProblemOf(online.problem)) : null
      status = (
        <>
          <span
            className={cn("flex min-w-0 items-center gap-1", WARN_TEXT)}
            title={reason ?? undefined}
          >
            <CircleAlert className="size-3 shrink-0" aria-hidden="true" />
            {reason
              ? t("online.unconfirmed", { reason: clauseOf(reason) })
              : t("online.unconfirmedPlain")}
          </span>
          <span aria-hidden="true">·</span>
          <button
            type="button"
            disabled={working}
            onClick={checkAgain}
            className="rounded-sm text-foreground underline decoration-foreground/35 underline-offset-2 outline-none hover:decoration-foreground focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-50"
          >
            {t("actions.checkAgain")}
          </button>
        </>
      )
    }
    const menuBusy = busy === "console" || busy === "signOut"
    body = (
      <Head
        glyph={<Avatar account={account} fetch={pages.avatar} />}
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
            {status ? (
              <>
                <span aria-hidden="true">·</span>
                {status}
              </>
            ) : null}
          </>
        }
        controls={
          hidden ? null : (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  size="icon-sm"
                  variant="ghost"
                  className={phone ? "size-11" : "size-7"}
                  aria-label={t("actions.more")}
                  aria-busy={menuBusy || undefined}
                  disabled={working}
                >
                  {menuBusy ? (
                    <Loader2 className="animate-spin" />
                  ) : (
                    <MoreHorizontal />
                  )}
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="min-w-44">
                <DropdownMenuItem onSelect={openConsole}>
                  <ArrowUpRight className="rtl:-scale-x-100" />
                  {t("actions.console")}
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={checkAgain}>
                  <RotateCw />
                  {t("actions.checkAgain")}
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem
                  variant="destructive"
                  onSelect={() => signOut(account.srn)}
                >
                  <LogOut className="rtl:-scale-x-100" />
                  {t("actions.signOut")}
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )
        }
      />
    )
  } else if (state.status === "credentialUnreadable") {
    // Not signed out: reading the keychain again may work (it may have been
    // locked), and signing out clears what it holds.
    body = (
      <Head
        glyph={ring}
        title={<Title>{t("unreadable")}</Title>}
        line={warnLine(say(srnProblemOf(state.problem)))}
        controls={
          <>
            <Button
              size="sm"
              variant="outline"
              className={touch}
              disabled={working}
              onClick={checkAgain}
            >
              {spinner("check")}
              {t("actions.tryAgain")}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className={touch}
              disabled={working}
              onClick={() => signOut()}
            >
              {spinner("signOut")}
              {t("actions.signOut")}
            </Button>
          </>
        }
      />
    )
  } else {
    // Codeg Web's own states; this account never answers them.
    body = (
      <Head
        glyph={ring}
        title={<Title>{t("title")}</Title>}
        line={t("unreadable")}
      />
    )
  }

  return (
    <section
      className={cn(phone ? PHONE_CARD : CARD, "overflow-hidden")}
      aria-label={t("title")}
      data-testid="srn-account-card"
      data-srn-status={state?.status ?? "loading"}
    >
      {body}
      {features ? <Features /> : null}
      {hidden ? null : signOutConfirm.dialog}
      {hidden ? null : tokenConfirm.dialog}
    </section>
  )
}

export function SrnAccountCard() {
  const way = useSyncExternalStore<InstanceSignInWay | null>(
    subscribeNothing,
    instanceSignInWay,
    unknownWay
  )
  if (way === "elsewhere") return <ManageOnComputer />
  return way ? <InstanceAccountCard way={way} /> : null
}
