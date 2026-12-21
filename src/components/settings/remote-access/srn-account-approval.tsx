"use client"

// "Devices signed in to the same SpaceRing account don't need confirmation":
// a device of this computer's SpaceRing account that picks this computer
// from the account's list is let in at once instead of asking the person
// here (off by default). The hint says what that costs: whoever takes over
// the SpaceRing account can then fully control this computer.

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { Switch } from "@/components/ui/switch"
import {
  getSrnAccountAutoApprove,
  setSrnAccountAutoApprove,
} from "@/lib/remote-access/api"

import { SubRow, useLooseT } from "./parts"
import { relayCommandErrorMessage } from "./relay-text"

export function SrnAccountApprovalSubRow() {
  const t = useTranslations("RemoteAccessSettings.relay.hosted")
  const lt = useLooseT()
  const tokenConfirm = useSharedTokenConfirm()
  /** `null` until read: the switch waits rather than show a guess. */
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    let live = true
    const read = async () => {
      try {
        const on = await getSrnAccountAutoApprove()
        if (live) setEnabled(on)
      } catch {
        // Left unread: the switch stays disabled.
      }
    }
    void read()
    return () => {
      live = false
    }
  }, [])

  const change = async (next: boolean) => {
    setBusy(true)
    try {
      const on = await tokenConfirm.run((...o) =>
        setSrnAccountAutoApprove(next, ...o)
      )
      setEnabled(on)
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      {tokenConfirm.dialog}
      <SubRow
        label={t("accountAutoApprove")}
        hint={t("accountAutoApproveHint")}
        inline
      >
        <Switch
          data-testid="srn-account-auto-approve"
          checked={enabled ?? false}
          disabled={enabled === null || busy}
          onCheckedChange={(next) => void change(next)}
          aria-label={t("accountAutoApprove")}
        />
      </SubRow>
    </>
  )
}
