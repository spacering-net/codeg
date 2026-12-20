"use client"

import {
  useCallback,
  useEffect,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from "react"
import {
  Bot,
  Bubbles,
  ChevronLeft,
  Compass,
  FileSpreadsheet,
  GitBranch,
  Globe,
  Keyboard,
  Menu,
  MessageSquareText,
  MonitorCog,
  SendHorizontal,
  Palette,
  Server,
  Settings,
  SlidersHorizontal,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { usePathname } from "next/navigation"
import { useRouter } from "next/navigation"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { AppToaster } from "@/components/ui/app-toaster"
import { cn } from "@/lib/utils"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { hasRemoteAccessUi } from "@/lib/remote-access/use-remote-access"
import { AppTitleBar } from "@/components/layout/app-title-bar"
import { useIsMobile } from "@/hooks/use-mobile"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { MOBILE_UI_PATH, replaceInto } from "@/lib/mobile-ui"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"

interface SettingsNavItem {
  href: string
  labelKey:
    | "general"
    | "appearance"
    | "agents"
    | "model_providers"
    | "collaboration"
    | "browser"
    | "computer_use"
    | "quick_messages"
    | "shortcuts"
    | "version_control"
    | "chat_channels"
    | "system"
    | "remote_access"
    | "logs"
  icon: ComponentType<{ className?: string }>
}

const SETTINGS_NAV_ITEMS: SettingsNavItem[] = [
  {
    href: "/settings/appearance",
    labelKey: "appearance",
    icon: Palette,
  },
  {
    href: "/settings/general",
    labelKey: "general",
    icon: SlidersHorizontal,
  },
  {
    href: "/settings/collaboration",
    labelKey: "collaboration",
    icon: Bubbles,
  },
  {
    href: "/settings/agents",
    labelKey: "agents",
    icon: Bot,
  },
  {
    href: "/settings/model-providers",
    labelKey: "model_providers",
    icon: Server,
  },
  {
    href: "/settings/quick-messages",
    labelKey: "quick_messages",
    icon: MessageSquareText,
  },
  {
    href: "/settings/browser",
    labelKey: "browser",
    icon: Compass,
  },
  {
    href: "/settings/computer-use",
    labelKey: "computer_use",
    icon: MonitorCog,
  },
  {
    href: "/settings/shortcuts",
    labelKey: "shortcuts",
    icon: Keyboard,
  },
  {
    href: "/settings/version-control",
    labelKey: "version_control",
    icon: GitBranch,
  },
  {
    href: "/settings/chat-channels",
    labelKey: "chat_channels",
    icon: SendHorizontal,
  },
  {
    href: "/settings/remote-access",
    labelKey: "remote_access",
    icon: Globe,
  },
  {
    href: "/settings/logs",
    labelKey: "logs",
    icon: FileSpreadsheet,
  },
  {
    href: "/settings/system",
    labelKey: "system",
    icon: Settings,
  },
]

interface SettingsShellProps {
  children: ReactNode
}

/**
 * The nav for one window. Only one entry is runtime-bound: Remote access is
 * listed where it can be managed — the desktop's own windows and a browser
 * on direct access — and inside a relay's Shell, where the page says to
 * manage it on the computer instead. A remote workspace window does not list
 * it: the remote access it would show is not this computer's.
 *
 * The Browser page is deliberately not runtime-bound. Most of what it holds
 * is a desktop browser engine, but site rules, what a server starting in a
 * terminal does and the terminal's link menu all still decide something in a
 * browser session, and that page is the only place they can be set.
 */
export function settingsNavItemsFor(options: {
  remoteAccess: boolean
}): SettingsNavItem[] {
  return SETTINGS_NAV_ITEMS.filter(
    (item) => item.labelKey !== "remote_access" || options.remoteAccess
  )
}

/** Whether this window lists the Remote access page (see
 *  {@link settingsNavItemsFor}). */
export function showsRemoteAccessNav(): boolean {
  if (typeof window === "undefined") return false
  return hasRemoteAccessUi() || isReachedThroughRelay()
}

function normalizePath(path: string): string {
  const noSuffix = path.replace(/\/index\.html$/, "").replace(/\.html$/, "")
  const noTrailingSlash = noSuffix.replace(/\/+$/, "")
  return noTrailingSlash || "/"
}

const noSubscribe = () => () => {}

/** Opened from the phone UI's "me" tab (`?from=mobile`, kept across the
 *  settings pages with the rest of the query): the shell leads back there
 *  and keeps clear of the phone's notch and home indicator (plan §2.4,
 *  seam S8). */
function useFromMobile(): boolean {
  return useSyncExternalStore(
    noSubscribe,
    () => new URLSearchParams(window.location.search).get("from") === "mobile",
    () => false
  )
}

function isWindowsRuntime(): boolean {
  if (typeof navigator === "undefined") return false
  const platform = navigator.platform.toLowerCase()
  const userAgent = navigator.userAgent.toLowerCase()
  return platform.includes("win") || userAgent.includes("windows")
}

export function SettingsShell({ children }: SettingsShellProps) {
  const t = useTranslations("SettingsShell")
  const pathname = usePathname()
  const router = useRouter()
  const normalizedPathname = normalizePath(pathname)
  const isMobile = useIsMobile()
  const fromMobile = useFromMobile()
  const tMobile = useTranslations("Mobile")
  const [navOpen, setNavOpen] = useState(false)

  useEffect(() => {
    document.title = `${t("title")} - codeg`
  }, [t])

  const navigateTo = useCallback(
    (href: string) => {
      if (typeof window === "undefined") return

      const target = normalizePath(href)
      const current = normalizePath(window.location.pathname)
      if (current === target) {
        setNavOpen(false)
        return
      }

      // Preserve current query string so the active remote workspace context
      // (`?remoteConnectionId=N`) carries over to sub-pages — without this,
      // navigating from /settings/appearance to /settings/agents drops the
      // remote id and the next page falls back to the local Tauri backend.
      const search = window.location.search
      const fullTarget = search ? `${target}${search}` : target

      if (isWindowsRuntime()) {
        window.location.assign(fullTarget)
        return
      }

      router.push(fullTarget)
      setNavOpen(false)
    },
    [router, setNavOpen]
  )

  const filteredNavItems = settingsNavItemsFor({
    remoteAccess: showsRemoteAccessNav(),
  })

  const navContent = (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="px-2 pb-2 text-2xs font-medium text-muted-foreground">
        {t("preferences")}
      </div>
      <ScrollArea className="min-h-0 flex-1">
        <nav className="space-y-1">
          {filteredNavItems.map((item) => {
            const Icon = item.icon
            const translationKey = `nav.${item.labelKey}` as const
            const active =
              normalizedPathname === item.href ||
              normalizedPathname.startsWith(`${item.href}/`)
            return (
              <Button
                key={item.href}
                variant={active ? "secondary" : "ghost"}
                size="sm"
                className={cn("w-full justify-start px-2")}
                type="button"
                onClick={() => navigateTo(item.href)}
                aria-current={active ? "page" : undefined}
              >
                <span className="inline-flex items-center gap-1">
                  <Icon className="h-3.5 w-3.5" />
                  {t(translationKey)}
                </span>
              </Button>
            )
          })}
        </nav>
      </ScrollArea>
    </div>
  )

  return (
    <div
      className={cn(
        "flex flex-col overflow-hidden bg-background text-foreground",
        fromMobile
          ? "h-dvh pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)]"
          : "h-screen"
      )}
    >
      <AppTitleBar
        left={
          fromMobile || isMobile ? (
            <div className="flex items-center gap-1">
              {fromMobile ? (
                // A full load, as every move between the two UIs — in place
                // of this entry, not over it: a push would leave the settings
                // under the phone UI, and Android's back would bounce between
                // the two.
                <Button
                  variant="ghost"
                  size="icon"
                  className="h-8 w-8"
                  aria-label={tMobile("back")}
                  onClick={() =>
                    replaceInto(
                      `${MOBILE_UI_PATH}?tab=settings`,
                      router.replace
                    )
                  }
                >
                  <ChevronLeft className="h-4 w-4 rtl:rotate-180" />
                </Button>
              ) : null}
              {isMobile ? (
                <Button
                  variant="ghost"
                  size="icon"
                  className="h-8 w-8"
                  onClick={() => setNavOpen(true)}
                >
                  <Menu className="h-4 w-4" />
                </Button>
              ) : null}
            </div>
          ) : undefined
        }
        center={
          <div className="text-sm font-bold tracking-tight">{t("title")}</div>
        }
      />

      <div className="flex-1 min-h-0 flex">
        {/* Desktop sidebar */}
        {!isMobile && (
          <aside className="flex min-h-0 w-56 shrink-0 flex-col border-e px-2 py-3">
            {navContent}
          </aside>
        )}

        {/* Mobile navigation Drawer. Opts back into press-outside-to-close,
            against the app-wide drawer default: it is navigation, and tapping
            the page it partially covers is how you put it away on a phone. */}
        {isMobile && (
          <Drawer
            open={navOpen}
            onOpenChange={setNavOpen}
            swipeDirection="left"
            disablePointerDismissal={false}
          >
            {/* rem so the nav grows with the zoom level like its own labels do,
                but capped against the viewport: 16.25rem at 150% is 390px, wider
                than the phone this drawer is for. */}
            <DrawerContent
              showCloseButton={false}
              className="w-[min(16.25rem,85vw)] p-3"
            >
              <DrawerTitle className="sr-only">{t("title")}</DrawerTitle>
              {navContent}
            </DrawerContent>
          </Drawer>
        )}

        <section className="flex-1 min-w-0 min-h-0 overflow-hidden">
          {/* The phone UI's settings: its pages leave out what the phone
              does not have (`useMobileUi`). */}
          {fromMobile ? (
            <MobileUiProvider>{children}</MobileUiProvider>
          ) : (
            children
          )}
        </section>
      </div>
      <AppToaster position="bottom-right" closeButton duration={4000} />
    </div>
  )
}
