"use client"

import { useEffect, useLayoutEffect, useRef } from "react"
import { ThemeDecorBoundary } from "@/components/theme-decor-boundary"
import { useThemeDecorRun, useThemeScene } from "@/hooks/use-appearance"
import {
  startParticles,
  type DecorArt,
  type DecorParticles,
} from "@/lib/theme-decor"

const NO_ART: Record<string, DecorArt> = {}

function Particles({
  groups,
  art,
}: {
  groups: DecorParticles[]
  art: Record<string, DecorArt>
}) {
  const ref = useRef<HTMLCanvasElement | null>(null)
  const run = useThemeDecorRun()
  useEffect(
    () =>
      ref.current ? startParticles(ref.current, groups, art, run) : undefined,
    [groups, art, run]
  )
  return <canvas ref={ref} />
}

/**
 * The scene of the chosen extension theme (`decor.scene`): a few painted
 * layers and the falling particles, behind everything in its parent, which
 * must be positioned and a stacking context of its own. Nothing without such
 * a theme, or while the user has a background image of their own.
 *
 * `workspace`: under the islands, which turn translucent while it is there.
 * `page`: under a page that has no islands (the settings), dimmed as a whole.
 */
export function ThemeScene({
  scope = "workspace",
}: {
  scope?: "workspace" | "page"
}) {
  return (
    <ThemeDecorBoundary>
      <Scene scope={scope} />
    </ThemeDecorBoundary>
  )
}

function Scene({ scope }: { scope: "workspace" | "page" }) {
  const { themeScene, setThemeSceneShown } = useThemeScene()
  const underIslands = themeScene !== null && scope === "workspace"
  // Before the paint: the islands turn translucent with the scene, not a
  // frame after it.
  useLayoutEffect(() => {
    if (!underIslands) return
    setThemeSceneShown(true)
    return () => setThemeSceneShown(false)
  }, [underIslands, setThemeSceneShown])
  if (!themeScene) return null
  const { scene, art } = themeScene
  return (
    <div aria-hidden className="theme-scene" data-scope={scope}>
      {scene.layers.map((_, index) => (
        // Painted by the theme's style sheet (`compile.ts`).
        <div key={index} data-theme-scene-layer={index} />
      ))}
      <div className="theme-scene-veil" />
      {scene.particles && scene.particles.length > 0 ? (
        <Particles groups={scene.particles} art={art ?? NO_ART} />
      ) : null}
    </div>
  )
}
