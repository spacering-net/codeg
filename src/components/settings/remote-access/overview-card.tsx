"use client"

// The top of the Remote access page: can anything reach this computer right
// now, through what, and how many devices are using it — and the one button
// that matters most, "Connect a device".

import { Plus } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import type { RelayStatus } from "@/lib/remote-access/types"

import { StatusDot, useLooseT } from "./parts"
import { selectedRegionName } from "./region-text"
import {
  linkStateText,
  linkTone,
  onlineRelayLinks,
  ownLinksOf,
  relayDisplayName,
  srnLinkOf,
  type StatusTone,
} from "./relay-text"

export interface OverviewChip {
  key: string
  tone: StatusTone
  label: string
  /** Shown in monospace after the label (an address). */
  detail?: string
}

/** The address part of `http://192.168.1.10:3080` (`192.168.1.10:3080`). */
function hostPort(address: string): string {
  try {
    return new URL(address).host
  } catch {
    return address
  }
}

export function OverviewCard({
  directOn,
  directPortBusy,
  directAddress,
  relayStatus,
  directClients,
  onConnect,
}: {
  directOn: boolean
  /** Direct access is off because its port is held by something else. */
  directPortBusy: boolean
  directAddress: string | null
  relayStatus: RelayStatus | null | undefined
  directClients: number | undefined
  onConnect: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.overview")
  const lt = useLooseT()
  const locale = useLocale()

  const chips: OverviewChip[] = []
  if (directOn) {
    chips.push({
      key: "direct",
      tone: "ok",
      label: lt("direct.title"),
      detail: directAddress ? hostPort(directAddress) : undefined,
    })
  } else if (directPortBusy) {
    chips.push({ key: "direct", tone: "error", label: t("directPortBusy") })
  }
  if (relayStatus?.enabled) {
    const srn = srnLinkOf(relayStatus)
    if (srn?.enabled) {
      const name = relayDisplayName(srn, lt)
      const account = relayStatus.srn
      if (!account.signedIn) {
        chips.push({
          key: srn.id,
          tone: "warn",
          label: t("needsSignIn", { name }),
        })
      } else if (account.needsScope) {
        chips.push({
          key: srn.id,
          tone: "warn",
          label: t("needsScope", { name }),
        })
      } else if (srn.state === "online") {
        const region = selectedRegionName(relayStatus.srnRegion, locale)
        chips.push({
          key: srn.id,
          tone: "ok",
          label: region ? t("withDetail", { name, detail: region }) : name,
        })
      } else {
        chips.push({
          key: srn.id,
          tone: linkTone(srn),
          label: t("withDetail", { name, detail: linkStateText(srn, lt) }),
        })
      }
    }
    for (const link of ownLinksOf(relayStatus)) {
      chips.push({
        key: link.id,
        tone: linkTone(link),
        label: link.enabled
          ? link.name
          : t("withDetail", {
              name: link.name,
              detail: lt("relay.linkState.off"),
            }),
      })
    }
  }

  const channels = (directOn ? 1 : 0) + onlineRelayLinks(relayStatus).length
  const devices =
    (relayStatus?.onlineDevices ?? 0) + (directOn ? (directClients ?? 0) : 0)
  const reachable = channels > 0

  return (
    <section className="flex flex-col gap-4 rounded-xl border bg-card p-4 sm:flex-row sm:items-center">
      <div className="min-w-0 flex-1 space-y-2">
        <div className="flex items-center gap-2 text-sm font-semibold">
          <StatusDot tone={reachable ? "ok" : "off"} />
          {reachable ? t("reachable", { channels, devices }) : t("unreachable")}
        </div>
        {chips.length > 0 ? (
          <div className="flex flex-wrap gap-1.5">
            {chips.map((chip) => (
              <span
                key={chip.key}
                className="inline-flex items-center gap-1.5 rounded-full border bg-muted/40 px-2.5 py-1 text-xs"
              >
                <StatusDot tone={chip.tone} />
                {chip.label}
                {chip.detail ? (
                  <code className="text-muted-foreground">{chip.detail}</code>
                ) : null}
              </span>
            ))}
          </div>
        ) : (
          <p className="text-xs text-muted-foreground">{t("noMethodHint")}</p>
        )}
      </div>
      <div className="flex shrink-0 flex-col items-start gap-1 sm:items-end">
        <Button
          onClick={onConnect}
          disabled={!reachable}
          title={reachable ? undefined : t("connectDisabledReason")}
        >
          <Plus className="size-4" />
          {t("connect")}
        </Button>
        {reachable ? null : (
          <span className="text-2xs text-muted-foreground">
            {t("connectDisabledReason")}
          </span>
        )}
      </div>
    </section>
  )
}
