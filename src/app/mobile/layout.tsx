import type { Viewport } from "next"

import { MobileLayoutClient } from "@/components/mobile/mobile-layout-client"

// Merged over the root layout's viewport (shallowly, key by key): only this
// route resizes its content for the on-screen keyboard, so the composer stays
// above it without the page scrolling under the header.
export const viewport: Viewport = {
  interactiveWidget: "resizes-content",
}

export default function MobileLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return <MobileLayoutClient>{children}</MobileLayoutClient>
}
