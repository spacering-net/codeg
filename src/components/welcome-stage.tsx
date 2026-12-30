"use client"

import { useEffect, useRef, useState, type RefObject } from "react"
import { ThemeDecorBoundary } from "@/components/theme-decor-boundary"
import { useThemeDecorRun, useThemeWelcome } from "@/hooks/use-appearance"
import {
  startWelcomeStage,
  type DecorArt,
  type DecorWelcome,
  type WelcomeStage as RunningStage,
} from "@/lib/theme-decor"

const NO_ART: Record<string, DecorArt> = {}

interface StageProps {
  active: boolean
  visible: boolean
}

const px = (value: number, scale: string) => `calc(${value}px * var(${scale}))`

/**
 * What the chosen extension theme puts on the page of a new conversation
 * (`decor.welcome`): a landscape, what falls and stays lying, and a figure.
 * Behind the content of its parent, which must be positioned; takes no clicks
 * and no focus. Nothing at all without such a theme.
 *
 * `active`: the page is that of a new conversation. When the first message
 * turns it into a conversation, it clears first and is gone a second later;
 * when that fails and the page is a new conversation's again, it is back as it
 * was, gone already or not.
 * `visible`: the page is in sight; else everything stands still.
 */
export function WelcomeStage(props: StageProps) {
  return (
    <ThemeDecorBoundary>
      <Stage {...props} />
    </ThemeDecorBoundary>
  )
}

function Stage({ active, visible }: StageProps) {
  const themeWelcome = useThemeWelcome()
  // Stays for its way out, and only if it was there before.
  const [present, setPresent] = useState(active)
  if (active && !present) setPresent(true)
  // How far it got; goes on from there when the theme or its mode changes, and
  // when the first message failed after all.
  const clockRef = useRef(0)
  if (!present || !themeWelcome) return null
  return (
    <Page
      welcome={themeWelcome.welcome}
      art={themeWelcome.art ?? NO_ART}
      active={active}
      visible={visible}
      clockRef={clockRef}
      onGone={() => setPresent(false)}
    />
  )
}

function Page({
  welcome,
  art,
  active,
  visible,
  clockRef,
  onGone,
}: {
  welcome: DecorWelcome
  art: Record<string, DecorArt>
  active: boolean
  visible: boolean
  clockRef: RefObject<number>
  onGone: () => void
}) {
  const root = useRef<HTMLDivElement | null>(null)
  const land = useRef<HTMLDivElement | null>(null)
  const piles = useRef<HTMLCanvasElement | null>(null)
  const flakes = useRef<HTMLCanvasElement | null>(null)
  const figure = useRef<HTMLDivElement | null>(null)
  const stage = useRef<RunningStage | null>(null)
  const gone = useRef(onGone)
  const run = useThemeDecorRun()
  useEffect(() => {
    gone.current = onGone
  })

  useEffect(() => {
    if (!root.current || !piles.current || !flakes.current) return
    const started = startWelcomeStage(
      {
        root: root.current,
        land: land.current,
        piles: piles.current,
        flakes: flakes.current,
        figure: figure.current,
      },
      welcome,
      art,
      run,
      clockRef.current
    )
    stage.current = started
    return () => {
      stage.current = null
      clockRef.current = started.clock
      started.stop()
    }
  }, [welcome, art, clockRef, run])
  useEffect(() => {
    stage.current?.setRunning(visible)
  }, [visible, welcome, art, run])
  useEffect(() => {
    if (active) stage.current?.comeBack()
    else stage.current?.leave(() => gone.current())
  }, [active, welcome, art, run])

  return (
    <div
      ref={root}
      aria-hidden
      className="welcome-stage"
      data-leaving={active ? undefined : ""}
    >
      {welcome.sky ? <div data-welcome-sky="" /> : null}
      {welcome.backdrop ? (
        <div ref={land} data-welcome-land="">
          {welcome.backdrop?.map((backdrop, index) => {
            const [width, height] = art[backdrop.art]?.box ?? [1, 1]
            return (
              <div
                key={index}
                // Painted by the theme's style sheet (`compile.ts`).
                data-welcome-backdrop={index}
                style={{
                  height: px(backdrop.height, "--welcome-scale"),
                  bottom: px(backdrop.bottom ?? 0, "--welcome-scale"),
                  width: `max(100%, ${px((backdrop.height * width) / height, "--welcome-scale")})`,
                }}
              />
            )
          })}
        </div>
      ) : null}
      {welcome.figure ? (
        <div
          ref={figure}
          className="welcome-figure"
          style={{
            width: px(welcome.figure.size[0], "--welcome-figure"),
            height: px(welcome.figure.size[1], "--welcome-figure"),
          }}
        >
          {welcome.figure.parts.map((part, index) => (
            <div
              key={index}
              data-welcome-part={index}
              data-idle={part.idle}
              style={{
                left: px(part.box[0], "--welcome-figure"),
                top: px(part.box[1], "--welcome-figure"),
                width: px(part.box[2], "--welcome-figure"),
                height: px(part.box[3], "--welcome-figure"),
              }}
            >
              {part.marks ? <div data-welcome-marks={index} /> : null}
            </div>
          ))}
        </div>
      ) : null}
      <canvas ref={piles} />
      <canvas ref={flakes} />
    </div>
  )
}
