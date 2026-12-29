// Who was signed in when this phone last read the computer's account, kept so
// that opening the app shows them at once. In the mobile app only, for the
// reasons `mobile-snapshot.ts` gives: there each computer's pages have a
// storage of their own, cleared when the computer is removed.

import { record } from "@/lib/srn-account/shape"
import type { SrnAccountSummary, SrnIdentity } from "@/lib/srn-account/types"
import { isNativeShell } from "@/lib/transport/detect"

const STORAGE_KEY = "codeg:mobile-srn-account"

/** The kept account as a summary. Nothing about SpaceRing having confirmed
 *  it: that was then. */
export function keptSrnAccount(): SrnAccountSummary | null {
  if (!isNativeShell()) return null
  try {
    const kept = record(
      JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "null")
    )
    if (typeof kept?.srn !== "number" || typeof kept.name !== "string") {
      return null
    }
    const account: SrnIdentity = {
      srn: kept.srn,
      name: kept.name,
      avatarPath: typeof kept.avatarPath === "string" ? kept.avatarPath : null,
    }
    // The app manages no account: always the computer's business.
    return {
      status: "signedIn",
      account,
      online: null,
      manage: "onComputer",
    }
  } catch {
    return null
  }
}

/** Keeps who `summary` says is signed in, or forgets them. */
export function keepSrnAccount(summary: SrnAccountSummary): void {
  // The computer has not read its own account yet.
  if (!isNativeShell() || summary.status === "loading") return
  try {
    if (summary.status === "signedIn" && summary.account) {
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify(summary.account))
    } else {
      window.localStorage.removeItem(STORAGE_KEY)
    }
  } catch {
    // No storage: the next opening starts by loading.
  }
}
