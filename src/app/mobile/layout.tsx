import type { Viewport } from "next"

import { MobileLayoutClient } from "@/components/mobile/mobile-layout-client"

// Merged over the root layout's viewport (shallowly, key by key): only this
// route resizes its content for the on-screen keyboard, so the composer stays
// above it without the page scrolling under the header. And it is held at
// its own scale: iOS zooms the page in on focusing a field whose text is
// under 16px — the desktop's components here have plenty — and does not zoom
// back out. Safari still lets a person pinch-zoom (it ignores the limit for
// that); an app's web view, like the phone app's, does not zoom at all.
export const viewport: Viewport = {
  interactiveWidget: "resizes-content",
  maximumScale: 1,
}

export default function MobileLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return <MobileLayoutClient>{children}</MobileLayoutClient>
}
