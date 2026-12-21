import type { Metadata, Viewport } from "next"
import "katex/dist/katex.min.css"
import "./globals.css"
import { AppI18nProvider } from "@/components/i18n-provider"
import { resolveRequestLocale } from "@/i18n/resolve-request-locale"
import { ThemeProvider } from "@/components/theme-provider"
import { toIntlLocale } from "@/lib/i18n"
import { APPEARANCE_INIT_SCRIPT } from "@/lib/appearance-script"
import {
  THEME_COLOR_DARK,
  THEME_COLOR_LIGHT,
  THEME_COLOR_MEDIA_DARK,
  THEME_COLOR_MEDIA_LIGHT,
} from "@/lib/theme-color"
import { AppearanceProvider } from "@/components/appearance-provider"
import { OverlayScrollbarsInit } from "@/components/overlay-scrollbars-init"
import { ClipboardFallbackInit } from "@/components/clipboard-fallback-init"
import { SecureInputGuardInit } from "@/components/secure-input-guard-init"
import { PrimarySelectionPasteInit } from "@/components/primary-selection-paste-init"
import { PersonalAgentNotifier } from "@/components/personal-agent-notifier"
import { PresenceHeartbeat } from "@/components/presence-heartbeat"
import { ServiceWorkerInit } from "@/components/service-worker-init"
import { RelayShellBridge } from "@/lib/relay/use-relay-shell-bridge"
import { NativeShellBridge } from "@/lib/native-shell-bridge"
import { WebConnectionGuard } from "@/components/connection/web-connection-guard"
import { WebVersionNotice } from "@/components/connection/web-version-notice"
import { WindowResizeGrips } from "@/components/layout/window-resize-grips"
import { CloseRequestDialog } from "@/components/workspace/close-request-dialog"
import { RemoteAccessApprovalHost } from "@/components/remote-access/approval-host"

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
  viewportFit: "cover",
  colorScheme: "dark light",
  // In-app light/dark overrides of these are applied by the pre-paint script
  // and ThemeProvider, see `@/lib/theme-color`.
  themeColor: [
    { media: THEME_COLOR_MEDIA_LIGHT, color: THEME_COLOR_LIGHT },
    { media: THEME_COLOR_MEDIA_DARK, color: THEME_COLOR_DARK },
  ],
}

export const metadata: Metadata = {
  title: "codeg",
  description: "AI Coding Agent Conversation Manager",
  icons: {
    icon: [
      { url: "/icon-32x32.png", sizes: "32x32", type: "image/png" },
      { url: "/icon-192x192.png", sizes: "192x192", type: "image/png" },
      { url: "/icon-512x512.png", sizes: "512x512", type: "image/png" },
      { url: "/icon.svg", type: "image/svg+xml" },
    ],
    apple: [
      { url: "/icon-128x128.png", sizes: "128x128", type: "image/png" },
      { url: "/icon-192x192.png", sizes: "192x192", type: "image/png" },
      { url: "/icon-512x512.png", sizes: "512x512", type: "image/png" },
    ],
  },
}

export default async function RootLayout({
  children,
}: {
  children: React.ReactNode
}) {
  const appLocale = await resolveRequestLocale()
  const initialLocale = toIntlLocale(appLocale)

  return (
    <html lang={initialLocale} suppressHydrationWarning>
      <head>
        {/* Written by hand rather than via `metadata.manifest`: Next only adds
            `crossOrigin="use-credentials"` there on Vercel preview builds.
            Without it the browser fetches the manifest without cookies, and
            an auth proxy in front of codeg-server answers with its login
            redirect instead of the manifest. */}
        <link
          rel="manifest"
          href="/manifest.json"
          crossOrigin="use-credentials"
        />
      </head>
      <body>
        {/* CSS-only dark background: applies before JS executes, preventing white flash in dark mode */}
        <style
          dangerouslySetInnerHTML={{
            __html: `@media(prefers-color-scheme:dark){html:not(.light){background-color:#09090b;color-scheme:dark}}`,
          }}
        />
        {/* Apply appearance preferences (theme color + zoom + dark class) before first paint to prevent FOUC */}
        <script dangerouslySetInnerHTML={{ __html: APPEARANCE_INIT_SCRIPT }} />
        {/* Suppress benign ResizeObserver loop warnings (W3C spec §3.3) */}
        <script>{`window.addEventListener("error",function(e){if(e.message&&e.message.indexOf("ResizeObserver")!==-1){e.stopImmediatePropagation();e.preventDefault()}});window.onerror=function(m){if(typeof m==="string"&&m.indexOf("ResizeObserver")!==-1)return true}`}</script>
        {/* No messages cross into the page here: AppI18nProvider starts from
            the English messages already in its own bundle, and shows only
            its boot screen until the language settings are read. Handing the
            messages over from the layout wrote the whole of en.json into
            every route's HTML and each of its RSC payloads — four copies a
            route, about half of the exported site. Nor may a
            NextIntlClientProvider be rendered here, even without a
            `messages` prop: from a Server Component it inherits them from
            i18n/request.ts. */}
        <AppI18nProvider initialLocale={initialLocale}>
          <ThemeProvider
            attribute="class"
            defaultTheme="system"
            enableSystem
            disableTransitionOnChange
            // The theme is on the page before it paints by
            // APPEARANCE_INIT_SCRIPT above. next-themes' own script is
            // only ever made on the client here — its provider mounts once
            // the language settings are read — where a script React makes
            // never runs, and React reports one made as code: a data block
            // is what it is.
            scriptProps={{ type: "application/json" }}
          >
            <AppearanceProvider>
              <OverlayScrollbarsInit />
              <ClipboardFallbackInit />
              <SecureInputGuardInit />
              <PrimarySelectionPasteInit />
              <PresenceHeartbeat />
              <PersonalAgentNotifier />
              <ServiceWorkerInit />
              <RelayShellBridge />
              <NativeShellBridge />
              <WebConnectionGuard />
              <WebVersionNotice />
              <WindowResizeGrips />
              {/* Self-gated to the main window: every route it can show
                    (/workspace, /login, the redirecting /) must be able to
                    answer a close press. */}
              <CloseRequestDialog />
              {/* Pairing approvals for remote access, over any workspace or
                  settings window; self-gated to those routes and to windows
                  that manage remote access. */}
              <RemoteAccessApprovalHost />
              {children}
            </AppearanceProvider>
          </ThemeProvider>
        </AppI18nProvider>
      </body>
    </html>
  )
}
