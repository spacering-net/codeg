"use client"

import {
  useEffect,
  useLayoutEffect,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { Loader2, MonitorOff, WifiOff } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { useWebLink } from "@/hooks/use-web-link"
import { openNativeSwitcher, useNativeShellInfo } from "@/lib/native-shell"
import { isNativeShell } from "@/lib/transport/detect"
import { retryWebLink } from "@/lib/transport/web-connection-store"
import { cn } from "@/lib/utils"

/** How long the link is down before anything is said: most drops (a phone
 *  back in the hand, a server restarting) are over sooner. */
const SAY_DROPPED_MS = 4_000
/** The same on a page that has yet to reach its computer. */
const SAY_CONNECTING_MS = 1_000
/** The same when the device itself is off the network. */
const SAY_OFFLINE_MS = 2_000
/** After this long the notice says what is wrong and offers a way on. */
const SAY_WHY_MS = 15_000
const STAGES = [
  SAY_CONNECTING_MS,
  SAY_OFFLINE_MS,
  SAY_DROPPED_MS,
  SAY_WHY_MS,
] as const
const TICK_MS = 250
/** Ticks this far apart: the page was asleep in between. */
const ASLEEP_MS = 2_000

/**
 * How long the link has been down in front of the person, in the steps the
 * notice cares for (`STAGES`). Time the page spent hidden or asleep does not
 * count: a phone taken out of the pocket gets the whole quiet start again.
 */
function useDownStage(down: boolean): number {
  const [stage, setStage] = useState(0)
  useEffect(() => {
    if (!down) return
    let start = Date.now()
    let last = start
    const tick = () => {
      const now = Date.now()
      if (now - last > ASLEEP_MS) start = now
      last = now
      const elapsed = now - start
      let reached = 0
      for (const at of STAGES) if (elapsed >= at) reached = at
      setStage(reached)
    }
    const onVisible = () => {
      if (document.visibilityState !== "visible") return
      start = Date.now()
      last = start
      setStage(0)
    }
    const timer = setInterval(tick, TICK_MS)
    document.addEventListener("visibilitychange", onVisible)
    return () => {
      clearInterval(timer)
      document.removeEventListener("visibilitychange", onVisible)
      setStage(0)
    }
  }, [down])
  return stage
}

function subscribeOnline(callback: () => void): () => void {
  window.addEventListener("online", callback)
  window.addEventListener("offline", callback)
  return () => {
    window.removeEventListener("online", callback)
    window.removeEventListener("offline", callback)
  }
}

function useOnline(): boolean {
  return useSyncExternalStore(
    subscribeOnline,
    () => navigator.onLine,
    () => true
  )
}

/** Marks what stands along the foot of a screen (the composer, the phone's
 *  tab bar): the notice floats over the one on screen. */
export const BOTTOM_DOCK_ATTRIBUTE = "data-bottom-dock"
/** Between the notice and what it floats over. */
const DOCK_GAP_PX = 10
/** A dock standing higher than this over the foot of the screen (the
 *  composer in the middle of an empty conversation) is not one. */
const DOCK_REACH_PX = 160
/** Screens change under the notice (another tab, a sheet, the keyboard):
 *  its place is looked up this often while it shows. */
const PLACE_EVERY_MS = 250

interface Place {
  left: number
  bottom: number
  maxWidth: number
}

function findPlace(): Place | null {
  const viewport = window.visualViewport
  const foot = viewport
    ? viewport.offsetTop + viewport.height
    : window.innerHeight
  let best: { rect: DOMRect; focused: boolean } | null = null
  const docks = document.querySelectorAll(`[${BOTTOM_DOCK_ATTRIBUTE}]`)
  for (const dock of docks) {
    const rect = dock.getBoundingClientRect()
    // Not laid out (a hidden tab), or not at the foot.
    if (rect.width === 0 || rect.height === 0) continue
    if (rect.bottom < foot - DOCK_REACH_PX || rect.top > foot) continue
    const focused = dock.contains(document.activeElement)
    if (
      best === null ||
      (focused && !best.focused) ||
      (focused === best.focused && rect.width > best.rect.width)
    ) {
      best = { rect, focused }
    }
  }
  if (!best) return null
  const { rect } = best
  return {
    left: Math.round(rect.left + rect.width / 2),
    bottom: Math.round(window.innerHeight - rect.top + DOCK_GAP_PX),
    maxWidth: Math.round(rect.width),
  }
}

function samePlace(a: Place | null, b: Place | null): boolean {
  if (a === null || b === null) return a === b
  return a.left === b.left && a.bottom === b.bottom && a.maxWidth === b.maxWidth
}

/**
 * The capsule itself: centred over whatever stands along the foot of the
 * screen, or over the foot itself. It floats: nothing on the page moves for
 * it. Lists and transcripts leave a little more room to scroll past their
 * end meanwhile (`--connection-notice-room`), so what it covers can be seen.
 */
function Capsule({
  icon,
  text,
  actions,
}: {
  icon: ReactNode
  text: string
  actions?: ReactNode
}) {
  const [place, setPlace] = useState<Place | null>(null)

  useLayoutEffect(() => {
    const update = () => {
      const next = findPlace()
      setPlace((prev) => (samePlace(prev, next) ? prev : next))
    }
    update()
    const timer = setInterval(update, PLACE_EVERY_MS)
    window.addEventListener("resize", update)
    window.visualViewport?.addEventListener("resize", update)
    const root = document.documentElement
    root.style.setProperty("--connection-notice-room", "3.5rem")
    return () => {
      clearInterval(timer)
      window.removeEventListener("resize", update)
      window.visualViewport?.removeEventListener("resize", update)
      root.style.removeProperty("--connection-notice-room")
    }
  }, [])

  return (
    <div
      className="pointer-events-none fixed z-40 flex -translate-x-1/2 justify-center"
      style={
        place
          ? {
              left: place.left,
              bottom: place.bottom,
              width: `min(${place.maxWidth}px, 100vw)`,
            }
          : {
              left: "50%",
              bottom: "calc(var(--safe-bottom, 0px) + 1rem)",
              width: "100vw",
            }
      }
    >
      <div
        role="status"
        data-connection-notice=""
        className={cn(
          "pointer-events-auto flex max-w-[calc(100%-1.75rem)] items-center gap-2 rounded-full bg-card/92 text-sm font-medium text-card-foreground shadow-[0_6px_22px_rgba(0,0,0,0.14)] ring-1 ring-border backdrop-blur-[14px] backdrop-saturate-[1.8] select-none",
          "animate-in fade-in-0 slide-in-from-bottom-2 duration-200 motion-reduce:animate-none",
          actions ? "h-11 ps-3.5 pe-1.5" : "h-10 ps-3 pe-4"
        )}
      >
        <span className="shrink-0 text-muted-foreground [&_svg]:size-4">
          {icon}
        </span>
        <span className="min-w-0 truncate">{text}</span>
        {actions ? (
          <span className="ms-1.5 flex shrink-0 gap-1.5">{actions}</span>
        ) : null}
      </div>
    </div>
  )
}

const ACTION = "h-8 rounded-full px-3 text-[0.8125rem]"

/**
 * Says that the link to the server is down, on whatever page is open: once
 * for the whole app, under `WebConnectionGuard`. Quiet for a while, then
 * that it is reconnecting, then what is wrong with a way on; gone without a
 * word once the link is back. What only the person can settle (a session
 * that ended, a phone the computer no longer takes) is the guard's dialog.
 */
export function ConnectionNotice() {
  const t = useTranslations("WebConnection")
  const link = useWebLink()
  const online = useOnline()
  const native = isNativeShell()
  const computer = useNativeShellInfo()?.host.name || t("theComputer")
  const down =
    link.state === "reconnecting" ||
    (link.state === "connected" && link.opening && native)
  const stage = useDownStage(down)
  // The person asked for this attempt: said so until it is over.
  const [asked, setAsked] = useState(false)
  if (asked && !link.trying) setAsked(false)

  if (!down) return null
  const spinner = <Loader2 className="animate-spin" aria-hidden />

  if (!online && stage >= SAY_OFFLINE_MS) {
    return (
      <Capsule
        icon={<WifiOff aria-hidden />}
        text={t(native ? "phoneOffline" : "deviceOffline")}
      />
    )
  }
  if (stage >= SAY_WHY_MS) {
    return (
      <Capsule
        icon={<MonitorOff aria-hidden />}
        text={
          !native
            ? t("serverUnreachable")
            : link.reason === "host_offline"
              ? t("computerOffline", { name: computer })
              : t("computerUnreachable", { name: computer })
        }
        actions={
          <>
            {native ? (
              <Button
                size="sm"
                variant="ghost"
                className={ACTION}
                onClick={() => void openNativeSwitcher()}
              >
                {t("switchComputer")}
              </Button>
            ) : null}
            <Button
              size="sm"
              className={ACTION}
              disabled={asked}
              onClick={() => {
                retryWebLink()
                setAsked(true)
              }}
            >
              {t(asked ? "retrying" : "retry")}
            </Button>
          </>
        }
      />
    )
  }
  if (native && !link.everReady && stage >= SAY_CONNECTING_MS) {
    return <Capsule icon={spinner} text={t("connecting")} />
  }
  if (stage >= SAY_DROPPED_MS) {
    return <Capsule icon={spinner} text={t("reconnecting")} />
  }
  return null
}
