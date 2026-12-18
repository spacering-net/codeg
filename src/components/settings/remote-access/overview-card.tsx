"use client"

// The status card at the top of the Remote access page: can anything reach
// this computer right now, through what, and how many devices are using it
// — with the one or two buttons that matter most next to it ("Add device",
// or what fixes SpaceRing). It shares the list rows' grid, so its text
// column lines up with theirs. The devices in use are not listed here; the
// list below has their dots.

import {
  AlertTriangle,
  ArrowUpRight,
  Loader2,
  MonitorSmartphone,
  QrCode,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import type { RelayStatus } from "@/lib/remote-access/types"
import { openInstanceConsole } from "@/lib/srn-account/instance"
import { srnProblemOf } from "@/lib/srn-account/problems"
import { useSrnProblemText } from "@/lib/srn-account/use-srn-problem-text"
import { cn } from "@/lib/utils"

import { ROW_GRID, useLooseT } from "./parts"
import { selectedRegionName } from "./region-text"
import {
  onlineRelayLinks,
  ownLinksOf,
  srnIssueOf,
  srnLinkOf,
} from "./relay-text"
import type { SrnSwitchController } from "./use-srn-switch"

type Tone = "ok" | "warn" | "off"

const ICON_TONE: Record<Tone, string> = {
  ok: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400",
  warn: "bg-amber-500/15 text-amber-700 dark:text-amber-400",
  off: "bg-muted text-muted-foreground",
}

export function StatusCard({
  directOn,
  relayStatus,
  devicesInUse,
  devicesAdded,
  srn,
  onAdd,
  onUseDirect,
  onChooseRegion,
}: {
  /** Direct access is on (served: it carries this page). */
  directOn: boolean
  /** `undefined` while loading; `null` when it could not be read. */
  relayStatus: RelayStatus | null | undefined
  /** Devices connected right now. */
  devicesInUse: number
  /** Devices in the list below. */
  devicesAdded: number
  srn: SrnSwitchController
  onAdd: () => void
  onUseDirect: () => void
  /** Opens the SpaceRing row's region setting. */
  onChooseRegion: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.status")
  const lt = useLooseT()
  const locale = useLocale()
  const say = useSrnProblemText()

  const srnLink = srnLinkOf(relayStatus)
  const srnOn = srnLink?.enabled ?? false
  const ownOn = ownLinksOf(relayStatus).some((link) => link.enabled)
  const online = onlineRelayLinks(relayStatus)
  const issue = srnIssueOf(relayStatus)
  const anyOn = directOn || srnOn || ownOn
  // SpaceRing's clock and this computer's far apart (set only past five
  // minutes): pairing codes and sign-in may fail until the clock is fixed.
  const skew = srnOn ? (relayStatus?.clockSkewSecs ?? null) : null
  const skewMinutes = skew !== null ? Math.round(Math.abs(skew) / 60) : null

  /** SpaceRing on, signed in first when needed. */
  const turnOnSrn = () => {
    if (relayStatus?.srn.signedIn && !relayStatus.srn.needsScope) {
      void srn.setEnabled(true)
    } else {
      srn.signIn(true)
    }
  }
  const srnSpinner =
    srn.busy || srn.signingIn ? (
      <Loader2 className="size-4 animate-spin" aria-hidden="true" />
    ) : (
      <SrnRingIcon className="size-4" />
    )

  const addButton = (variant: "default" | "outline") => (
    <Button key="add" variant={variant} onClick={onAdd}>
      <QrCode className="size-4" aria-hidden="true" />
      {t("add")}
    </Button>
  )

  if (!anyOn) {
    return (
      <section
        aria-label={t("label")}
        className={cn(ROW_GRID, "rounded-xl border bg-card")}
      >
        <span
          className={cn(
            "grid size-9 place-items-center rounded-[10px]",
            ICON_TONE.off
          )}
        >
          <MonitorSmartphone className="size-[18px]" aria-hidden="true" />
        </span>
        <div className="col-span-2 flex min-w-0 flex-col gap-1">
          <h2 className="text-[13.5px] leading-5 font-semibold">
            {t("offTitle")}
          </h2>
          <p className="text-xs leading-[18px] text-muted-foreground">
            {t("offDescription")}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <Button
              disabled={relayStatus === null || srn.busy}
              onClick={turnOnSrn}
            >
              {srnSpinner}
              {t("turnOnSrn")}
            </Button>
            <Button variant="outline" onClick={onUseDirect}>
              {t("useDirect")}
            </Button>
          </div>
        </div>
      </section>
    )
  }

  const using =
    devicesInUse > 0
      ? t("inUse", { count: devicesInUse })
      : devicesAdded > 0
        ? t("noneInUse")
        : t("noneAdded")

  let tone: Tone = "ok"
  let title = ""
  let line = ""
  const actions: React.ReactNode[] = []
  if (issue) {
    tone = "warn"
    switch (issue.kind) {
      case "signIn":
        title = t("issue.signInTitle")
        line = t("issue.signIn")
        break
      case "scope":
        title = t("issue.scopeTitle")
        line = t("issue.scope")
        break
      case "region":
        title = t("issue.regionTitle")
        line = lt("relay.region.status.missing")
        break
      case "stopped":
        title = t("issue.stoppedTitle")
        line = lt(`relay.linkError.${issue.code}`)
        break
    }
    let fix: React.ReactNode = null
    if (issue.kind === "signIn" || issue.kind === "scope") {
      fix = (
        <Button key="fix" onClick={() => srn.signIn(true)}>
          {srn.signingIn ? (
            <Loader2 className="size-4 animate-spin" aria-hidden="true" />
          ) : null}
          {issue.kind === "signIn" ? t("signInAgain") : t("reauthorize")}
        </Button>
      )
    } else if (issue.kind === "region") {
      fix = (
        <Button key="fix" onClick={onChooseRegion}>
          {t("chooseRegion")}
        </Button>
      )
    } else if (issue.kind === "stopped" && issue.code === "srn_host_limit") {
      // Room is made in SpaceRing's console: a computer removed there, or
      // the plan changed. Opened inside the click (a new tab on the web).
      fix = (
        <Button
          key="fix"
          onClick={() => {
            openInstanceConsole().catch((error: unknown) => {
              toast.error(say(srnProblemOf(error)))
            })
          }}
        >
          <ArrowUpRight className="rtl:-scale-x-100" aria-hidden="true" />
          {t("openConsole")}
        </Button>
      )
    }
    actions.push(addButton(fix ? "outline" : "default"))
    if (fix) actions.push(fix)
  } else if (online.length > 0) {
    title = t("anyNetworkTitle")
    const via: string[] = []
    for (const link of online) {
      if (link.kind === "srn") {
        const region = selectedRegionName(relayStatus?.srnRegion, locale)
        via.push(
          region ? t("viaSrnRegion", { region }) : lt("relay.hosted.shortName")
        )
      } else {
        via.push(link.name)
      }
    }
    if (directOn) via.push(lt("direct.title"))
    line = t("via", { methods: via.join(lt("listSeparator")) })
    actions.push(addButton("default"))
  } else if (directOn) {
    title = t("directOnlyTitle")
    line = t("directOnly")
    if (!srnOn) {
      actions.push(
        <Button
          key="srn"
          variant="outline"
          disabled={relayStatus === null || srn.busy}
          onClick={turnOnSrn}
        >
          {srnSpinner}
          {t("turnOnSrnShort")}
        </Button>
      )
    }
    actions.push(addButton("default"))
  } else {
    tone = "off"
    title = t("unreachableTitle")
    line = t("connecting")
    actions.push(addButton("default"))
  }

  return (
    <section
      aria-label={t("label")}
      className={cn(ROW_GRID, "rounded-xl border bg-card")}
    >
      <span
        className={cn(
          "grid size-9 place-items-center rounded-[10px]",
          ICON_TONE[tone]
        )}
      >
        {tone === "warn" ? (
          <AlertTriangle className="size-[18px]" aria-hidden="true" />
        ) : (
          <MonitorSmartphone className="size-[18px]" aria-hidden="true" />
        )}
      </span>
      <div className="flex min-w-0 flex-col gap-0.5">
        <h2 className="text-[13.5px] leading-5 font-semibold">{title}</h2>
        <p className="text-xs leading-[18px] text-muted-foreground">
          {line} · {using}
        </p>
        {skewMinutes !== null ? (
          <p
            role="status"
            data-testid="relay-clock-skew"
            className="flex items-start gap-1.5 text-xs leading-[18px] text-amber-700 dark:text-amber-400"
          >
            <AlertTriangle
              className="mt-0.5 size-3.5 shrink-0"
              aria-hidden="true"
            />
            {t("clockSkew", { minutes: skewMinutes })}
          </p>
        ) : null}
      </div>
      <div className="flex flex-wrap items-center justify-end gap-2">
        {actions}
      </div>
    </section>
  )
}
