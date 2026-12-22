"use client"

import * as React from "react"

const OverlaySafeAreaContext = React.createContext<HTMLElement | null>(null)

/**
 * Keeps the menus and popovers under it out of the phone's safe areas: the
 * notch and status bar, the home indicator (`--safe-*` in globals.css). The
 * page is drawn under those (`viewport-fit=cover`), so to a layer that only
 * knows the viewport they are free room, and a tall one opened from the
 * composer runs up behind the clock.
 *
 * It draws an unseen box over the area that is clear, and hands it to the
 * layers as their collision boundary. An element rather than numbers: it is
 * measured each time a layer is placed, so a turned phone, or insets the app
 * reports late, need nothing done. Only the phone UI mounts it.
 */
export function OverlaySafeAreaProvider({
  children,
}: {
  children: React.ReactNode
}) {
  const [box, setBox] = React.useState<HTMLElement | null>(null)
  return (
    <OverlaySafeAreaContext.Provider value={box}>
      <div
        ref={setBox}
        aria-hidden
        data-slot="overlay-safe-area"
        className="pointer-events-none invisible fixed top-[var(--safe-top)] right-[var(--safe-right)] bottom-[var(--safe-bottom)] left-[var(--safe-left)]"
      />
      {children}
    </OverlaySafeAreaContext.Provider>
  )
}

/**
 * The box a layer has to stay in, for a Radix content's `collisionBoundary`.
 * `undefined` where there is none — everywhere but the phone UI — which is
 * Radix's own default: the viewport. (Not `null`: Radix counts that as a
 * boundary given.)
 */
export function useOverlaySafeArea(): HTMLElement | undefined {
  return React.useContext(OverlaySafeAreaContext) ?? undefined
}
