"use client"

/**
 * Confirming an action with the access token. A browser on codeg-server's
 * direct access signs in with its own device token after the first time;
 * the server refuses it what decides who may reach this Codeg — turning
 * relays on and off, choosing SpaceRing's region, pairing and approving
 * devices, resetting the identity, command-line access, signing this Codeg
 * in to SpaceRing — with 403 `shared_token_required`. The server takes the
 * shared access token for any one request instead, so the action is not
 * lost: a dialog on the page asks for the token, and the same call goes
 * again carrying it (`CallOptions.authToken`). The token goes with that one
 * request and is not kept anywhere.
 *
 * The desktop app never gets this answer (its calls are the person at the
 * computer), and inside the relay Shell these actions are not offered.
 *
 * ```tsx
 * const confirm = useSharedTokenConfirm()
 * try {
 *   await confirm.run((...o) => setRelaySrnEnabled(true, ...o))
 * } catch (e) {
 *   if (isSharedTokenCancel(e)) return
 *   toast.error(...)
 * }
 * // …and render {confirm.dialog} once.
 * ```
 *
 * The call is first made with no options at all (`...o` is empty), then
 * with the token: a call that does not need it stays exactly as it was.
 */

import { useCallback, useRef, useState, type ReactNode } from "react"
import { KeyRound } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { extractAppCommandError } from "@/lib/app-error"
import {
  AUTH_TOKEN_REJECTED_DETAIL,
  type CallOptions,
} from "@/lib/transport/types"

/** The 403 detail of an action a device token may not take. */
export const SHARED_TOKEN_REQUIRED_DETAIL = "shared_token_required"

function detailOf(error: unknown): string | null {
  return extractAppCommandError(error)?.detail?.trim() ?? null
}

/** Whether a call was refused because it needs the shared access token. */
export function isSharedTokenRequired(error: unknown): boolean {
  return detailOf(error) === SHARED_TOKEN_REQUIRED_DETAIL
}

/** The person closed the dialog instead of confirming: nothing to say. */
export class SharedTokenCancelled extends Error {
  constructor() {
    super("Confirming with the access token was cancelled")
    this.name = "SharedTokenCancelled"
  }
}

export function isSharedTokenCancel(
  error: unknown
): error is SharedTokenCancelled {
  return error instanceof SharedTokenCancelled
}

/** A call that takes the options last: called with none, then with the
 *  token. */
export type SharedTokenCall<T> = (
  ...options: [options?: CallOptions]
) => Promise<T>

export interface SharedTokenConfirm {
  /**
   * Runs `call`. Refused for want of the access token, it asks for it and
   * resolves with the call made again carrying it; rejects with
   * {@link SharedTokenCancelled} when the person closes the dialog, and
   * with the call's own error otherwise.
   */
  run: <T>(call: SharedTokenCall<T>) => Promise<T>
  /** Render once, where the actions are. */
  dialog: ReactNode
}

interface Pending {
  /** The call again, with the typed token; resolves `run` once it goes
   *  through. */
  attempt: (token: string) => Promise<void>
  /** Closed without confirming. */
  cancel: () => void
  /** Confirmed, but the action itself failed. */
  fail: (error: unknown) => void
}

export function useSharedTokenConfirm(
  options: {
    /** Use the confirmed token again for this surface's later calls
     *  (kept in memory until it unmounts, never stored): the "Add device"
     *  dialog renews its pairing every few minutes while open. */
    remember?: boolean
  } = {}
): SharedTokenConfirm {
  const t = useTranslations("RemoteAccess.sharedToken")
  const remember = options.remember ?? false
  const [open, setOpen] = useState(false)
  const [token, setToken] = useState("")
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const pendingRef = useRef<Pending | null>(null)
  const rememberedRef = useRef<string | null>(null)

  const close = useCallback(() => {
    setOpen(false)
    setToken("")
    setError(null)
    setBusy(false)
  }, [])

  const run = useCallback(
    async <T,>(call: SharedTokenCall<T>): Promise<T> => {
      const remembered = remember ? rememberedRef.current : null
      try {
        return remembered !== null
          ? await call({ authToken: remembered })
          : await call()
      } catch (e) {
        const rejected =
          remembered !== null && detailOf(e) === AUTH_TOKEN_REJECTED_DETAIL
        if (rejected) rememberedRef.current = null
        if (!isSharedTokenRequired(e) && !rejected) throw e
      }
      return new Promise<T>((resolve, reject) => {
        // One question at a time: an earlier one still open gives way.
        pendingRef.current?.cancel()
        const pending: Pending = {
          attempt: async (typed) => {
            const result = await call({ authToken: typed })
            if (remember) rememberedRef.current = typed
            resolve(result)
          },
          cancel: () => reject(new SharedTokenCancelled()),
          fail: reject,
        }
        pendingRef.current = pending
        setToken("")
        setError(null)
        setBusy(false)
        setOpen(true)
      })
    },
    [remember]
  )

  const cancel = () => {
    const pending = pendingRef.current
    pendingRef.current = null
    close()
    pending?.cancel()
  }

  const submit = () => {
    const pending = pendingRef.current
    const typed = token.trim()
    if (!pending || !typed || busy) return
    setBusy(true)
    setError(null)
    // Called inside the submit itself: a call that opens a tab (the
    // SpaceRing sign-in) does so with the person's click.
    pending
      .attempt(typed)
      .then(() => {
        if (pendingRef.current === pending) pendingRef.current = null
        close()
      })
      .catch((e: unknown) => {
        if (pendingRef.current !== pending) return
        const detail = detailOf(e)
        if (detail === AUTH_TOKEN_REJECTED_DETAIL) {
          setError(t("wrongToken"))
          setBusy(false)
        } else if (detail === SHARED_TOKEN_REQUIRED_DETAIL) {
          // A token the server knows, but a device's.
          setError(t("notSharedToken"))
          setBusy(false)
        } else {
          // Confirmed; the action itself failed: the caller says why.
          pendingRef.current = null
          close()
          pending.fail(e)
        }
      })
  }

  const dialog = (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        // Not while the confirmed call is on its way: it may still land.
        if (!next && !busy) cancel()
      }}
    >
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription>{t("description")}</DialogDescription>
        </DialogHeader>
        <form
          className="space-y-3"
          onSubmit={(e) => {
            e.preventDefault()
            submit()
          }}
        >
          <div className="relative">
            <KeyRound
              className="pointer-events-none absolute start-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              type="password"
              aria-label={t("label")}
              placeholder={t("label")}
              autoComplete="off"
              spellCheck={false}
              autoFocus
              className="ps-8"
              value={token}
              aria-invalid={error !== null || undefined}
              onChange={(e) => {
                setToken(e.target.value)
                setError(null)
              }}
            />
          </div>
          {error ? (
            <p role="alert" className="text-xs text-destructive">
              {error}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              onClick={cancel}
            >
              {t("cancel")}
            </Button>
            <Button type="submit" disabled={!token.trim() || busy}>
              {t("confirm")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )

  return { run, dialog }
}
