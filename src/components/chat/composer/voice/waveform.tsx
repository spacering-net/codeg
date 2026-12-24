"use client"

// After t3code's `VoiceLevelLine.tsx` (https://github.com/pingdotgg/t3code,
// MIT, Copyright (c) 2026 T3 Tools Inc.).

import { useEffect, useRef } from "react"

import { useReducedMotion } from "@/hooks/use-chat-motion"
import { cn } from "@/lib/utils"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

const BAR_WIDTH = 2
const BAR_PITCH = 5
const MIN_BAR_HEIGHT = 2
/** Under reduced motion every bar keeps this share of the height, and only
 *  how strong it is drawn follows the voice. */
const STILL = 0.35
/** Bars for a row a good 2500 px wide. */
const HISTORY = 512
/** The share of the row over which the oldest bars fade in. */
const OLD_EDGE = 0.2

/**
 * How loud it is, newest at the end, in the text colour it inherits. Drawn
 * straight on the canvas as each level comes, without a React render.
 */
export function Waveform({
  onLevel,
  className,
}: {
  onLevel: ComposerVoice["onLevel"]
  className?: string
}) {
  const reduced = useReducedMotion()
  const canvasRef = useRef<HTMLCanvasElement>(null)
  // Outlives a new `onLevel`, so the row does not start over.
  const history = useRef<number[]>([])

  useEffect(() => {
    const canvas = canvasRef.current
    const context = canvas?.getContext("2d")
    if (!canvas || !context) return
    const draw = () => {
      const width = canvas.clientWidth
      const height = canvas.clientHeight
      const scale = window.devicePixelRatio || 1
      const pixelWidth = Math.round(width * scale)
      const pixelHeight = Math.round(height * scale)
      if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
        canvas.width = pixelWidth
        canvas.height = pixelHeight
      }
      context.setTransform(scale, 0, 0, scale, 0, 0)
      context.clearRect(0, 0, width, height)
      context.fillStyle = getComputedStyle(canvas).color
      const levels = history.current
      const current = levels[levels.length - 1] ?? 0
      const bars = Math.max(
        1,
        Math.floor((width + BAR_PITCH - BAR_WIDTH) / BAR_PITCH)
      )
      for (let bar = 0; bar < bars; bar += 1) {
        const level = levels[levels.length - bars + bar] ?? 0
        const barHeight = Math.max(
          MIN_BAR_HEIGHT,
          (reduced ? STILL : level) * height
        )
        const strength = 0.35 + (reduced ? current : level) * 0.65
        const position = bars > 1 ? bar / (bars - 1) : 1
        context.globalAlpha = strength * Math.min(1, position / OLD_EDGE)
        context.fillRect(
          bar * BAR_PITCH,
          (height - barHeight) / 2,
          BAR_WIDTH,
          barHeight
        )
      }
    }
    draw()
    return onLevel((level) => {
      const levels = history.current
      levels.push(level)
      if (levels.length > HISTORY) levels.shift()
      draw()
    })
  }, [onLevel, reduced])

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      className={cn("block min-w-0", className)}
    />
  )
}
