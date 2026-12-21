"use client"

// The SpaceRing region: the setting in the expanded SpaceRing row (the
// region in use and this computer's latency to each, a refresh, one status
// line) and the dialog that asks for a region the first time SpaceRing is
// turned on. Only regions are shown; which node of a region carries the link is
// the backend's business.

import { useEffect, useRef, useState } from "react"
import { Loader2, RefreshCw } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
} from "@/components/remote-access/shared-token-confirm"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  measureSrnRegions,
  refreshSrnRegions,
  setRelaySrnEnabled,
  setSrnRegion,
} from "@/lib/remote-access/api"
import type {
  RelaySrnRegion,
  RelaySrnRegionStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

import { cn } from "@/lib/utils"

import { StatusDot, SubRow, useLooseT, WARN_TEXT } from "./parts"
import {
  fastestRegion,
  REGION_REFRESH_MIN_INTERVAL_MS,
  regionLatencyText,
  regionName,
  regionOptions,
  regionStatusLine,
} from "./region-text"
import { relayCommandErrorMessage, srnEnableErrorMessage } from "./relay-text"

/**
 * A manual refresh of the region list and latencies: off while one runs,
 * and for {@link REGION_REFRESH_MIN_INTERVAL_MS} after each (the backend
 * would only merge a quicker one into the last).
 */
function useRegionRefresh(after: () => Promise<void>) {
  const lt = useLooseT()
  const [running, setRunning] = useState(false)
  /** Unix ms until which the button rests; 0 when it does not. */
  const [restUntil, setRestUntil] = useState(0)

  useEffect(() => {
    if (restUntil === 0) return
    const timer = window.setTimeout(
      () => setRestUntil(0),
      Math.max(0, restUntil - Date.now())
    )
    return () => window.clearTimeout(timer)
  }, [restUntil])

  const disabled = running || restUntil !== 0
  const run = async () => {
    if (disabled) return
    setRunning(true)
    setRestUntil(Date.now() + REGION_REFRESH_MIN_INTERVAL_MS)
    try {
      await refreshSrnRegions()
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setRunning(false)
      void after()
    }
  }

  return { running, disabled, run }
}

/** Measures the latency to every region in the background, never in the
 *  way: the backend reuses numbers under 5 minutes old, and each region's
 *  number comes in on its own through the status event. A failure (say,
 *  on a page that came in through a relay) only leaves the numbers out. */
export async function measureRegionsQuietly(): Promise<void> {
  try {
    await measureSrnRegions()
  } catch {
    // The numbers stay out; the picker works without them.
  }
}

/**
 * Background latency measurements for the region setting: one when it
 * shows, one each time the picker opens. `measuring` while any is out.
 */
function useRegionMeasure() {
  const [shown, setShown] = useState(true)
  const [opened, setOpened] = useState(0)

  useEffect(() => {
    let alive = true
    void measureRegionsQuietly().then(() => {
      if (alive) setShown(false)
    })
    return () => {
      alive = false
    }
  }, [])

  const measure = () => {
    setOpened((n) => n + 1)
    void measureRegionsQuietly().then(() => setOpened((n) => n - 1))
  }

  return { measuring: shown || opened > 0, measure }
}

/** "Japan · 82 ms", or the name alone before it was measured. */
function optionLabel(
  region: RelaySrnRegion,
  locale: string,
  latency: string | null
): string {
  const name = regionName(region, locale)
  return latency ? `${name} · ${latency}` : name
}

/**
 * The region setting of the expanded SpaceRing row: the region in use and
 * this computer's latency to each, a refresh, and — instead of the usual
 * hint — the one status line when a switch is under way or the region
 * needs attention.
 */
export function SrnRegionSubRow({
  status,
  refresh,
}: {
  status: RelayStatus
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay.region")
  const lt = useLooseT()
  const locale = useLocale()
  const region = status.srnRegion
  /** A switch asked for here that the status does not show yet. */
  const [pending, setPending] = useState<string | null>(null)
  const regionRefresh = useRegionRefresh(refresh)
  const regionMeasure = useRegionMeasure()
  const tokenConfirm = useSharedTokenConfirm()

  const options = regionOptions(region)
  const current = pending ?? region.switching?.to ?? region.selected
  // A region the menu does not offer (gone from the config) shows the
  // placeholder rather than a blank.
  const value = current && options.some((r) => r.id === current) ? current : ""
  const line = regionStatusLine(region, locale, lt, pending)

  const choose = async (id: string) => {
    if (id === region.selected && !region.switching) return
    setPending(id)
    try {
      await tokenConfirm.run((...o) => setSrnRegion(id, ...o))
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
    } finally {
      setPending(null)
      void refresh()
    }
  }

  const hint = line ? (
    <span
      role="status"
      data-kind={line.kind}
      className={cn(
        "inline-flex items-center gap-1.5",
        line.tone === "busy" ? "text-muted-foreground" : WARN_TEXT
      )}
    >
      <StatusDot tone={line.tone === "error" ? "warn" : line.tone} />
      {line.text}
    </span>
  ) : (
    t("hint")
  )

  return (
    <>
      {tokenConfirm.dialog}
      <SubRow label={t("label")} hint={hint}>
        <Button
          size="icon-sm"
          variant="ghost"
          className="size-7"
          aria-label={t("refresh")}
          title={t("refreshHint")}
          disabled={regionRefresh.disabled}
          onClick={() => void regionRefresh.run()}
        >
          {regionRefresh.running || regionMeasure.measuring ? (
            <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
          ) : (
            <RefreshCw className="size-3.5" aria-hidden="true" />
          )}
        </Button>
        <Select
          value={value}
          onValueChange={(id) => void choose(id)}
          onOpenChange={(open) => {
            if (open) regionMeasure.measure()
          }}
        >
          <SelectTrigger
            size="sm"
            className="h-[30px] w-60 text-[12.5px] max-sm:flex-1"
            aria-label={t("selectLabel")}
          >
            <SelectValue placeholder={t("placeholder")} />
          </SelectTrigger>
          <SelectContent align="end">
            {options.map((r) => (
              <SelectItem
                key={r.id}
                value={r.id}
                badge={r.retired ? t("retiring") : null}
              >
                {optionLabel(r, locale, regionLatencyText(r, lt))}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </SubRow>
    </>
  )
}

/**
 * Asks for a region before SpaceRing is turned on for the first time.
 * Mounted only while open, so each opening measures afresh: the list is
 * refreshed and the fastest reachable region chosen for the user, who may
 * pick another. Confirming saves the region, then turns SpaceRing on.
 */
export function SrnRegionDialog({
  status,
  onOpenChange,
  onDone,
}: {
  status: RelayStatus
  onOpenChange: (open: boolean) => void
  /** After the region was saved (whether turning on then worked or not). */
  onDone: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.relay.region")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const locale = useLocale()
  const [measuring, setMeasuring] = useState(true)
  /** The answer of this dialog's refresh; until then, what the page had. */
  const [measured, setMeasured] = useState<RelaySrnRegionStatus | null>(null)
  const [choice, setChoice] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  // Choosing and turning on are one action: confirmed once.
  const tokenConfirm = useSharedTokenConfirm({ remember: true })
  const knownRef = useRef(status.srnRegion)
  useEffect(() => {
    knownRef.current = status.srnRegion
  })

  useEffect(() => {
    let alive = true
    void refreshSrnRegions()
      .then((next) => next.srnRegion)
      .catch(() => null)
      .then((next) => {
        if (!alive) return
        if (next) setMeasured(next)
        const best =
          fastestRegion(next?.regions ?? []) ??
          fastestRegion(knownRef.current.regions)
        // A pick made while measuring stands.
        setChoice((prev) => prev ?? best)
        setMeasuring(false)
      })
    return () => {
      alive = false
    }
  }, [])

  const regions = measured ?? status.srnRegion
  const options = regionOptions(regions)
  const best = measuring ? null : fastestRegion(regions.regions)

  const confirm = async () => {
    if (!choice || busy) return
    setBusy(true)
    try {
      await tokenConfirm.run((...o) => setSrnRegion(choice, ...o))
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
      setBusy(false)
      return
    }
    try {
      await tokenConfirm.run((...o) => setRelaySrnEnabled(true, ...o))
    } catch (e) {
      if (!isSharedTokenCancel(e)) toast.error(srnEnableErrorMessage(e, lt))
    }
    setBusy(false)
    onOpenChange(false)
    onDone()
  }

  return (
    <>
      <Dialog open onOpenChange={onOpenChange}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("dialogTitle")}</DialogTitle>
            <DialogDescription>{t("dialogDescription")}</DialogDescription>
          </DialogHeader>
          <div className="space-y-2">
            {options.length > 0 ? (
              <RadioGroup
                value={choice ?? ""}
                onValueChange={setChoice}
                aria-label={t("dialogTitle")}
                className="gap-1.5"
              >
                {options.map((r) => {
                  const id = `srn-region-${r.id}`
                  const latency = regionLatencyText(r, lt)
                  const detail = [
                    latency,
                    r.id === best ? t("recommended") : null,
                  ].filter((part): part is string => Boolean(part))
                  return (
                    <label
                      key={r.id}
                      htmlFor={id}
                      className="flex cursor-pointer items-center gap-3 rounded-xl border px-3 py-2.5 text-sm hover:bg-muted/40"
                    >
                      <RadioGroupItem id={id} value={r.id} />
                      <span className="min-w-0 flex-1 truncate">
                        {regionName(r, locale)}
                      </span>
                      <span className="shrink-0 text-xs text-muted-foreground">
                        {/* Each region's number shows as soon as it is in. */}
                        {measuring && latency === null ? (
                          <Loader2
                            className="size-3.5 animate-spin"
                            aria-label={t("measuring")}
                          />
                        ) : (
                          detail.join(" · ")
                        )}
                      </span>
                    </label>
                  )
                })}
              </RadioGroup>
            ) : (
              <p className="text-xs text-muted-foreground">
                {measuring ? t("measuring") : t("empty")}
              </p>
            )}
            <p className="text-xs leading-5 text-muted-foreground">
              {t("dialogLatencyNote")}
            </p>
          </div>
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={() => onOpenChange(false)}
            >
              {td("cancel")}
            </Button>
            <Button
              type="button"
              disabled={!choice || busy}
              onClick={() => void confirm()}
            >
              {busy ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
              ) : null}
              {t("confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {tokenConfirm.dialog}
    </>
  )
}
