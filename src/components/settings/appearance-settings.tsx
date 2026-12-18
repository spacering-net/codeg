"use client"

import {
  LayoutGrid,
  Monitor,
  Moon,
  MoveHorizontal,
  PanelsTopLeft,
  Sparkles,
  SquareTerminal,
  Sun,
  Type,
} from "lucide-react"
import { useMemo, useState } from "react"
import { useLocale, useTranslations } from "next-intl"
import { useTheme } from "next-themes"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Button } from "@/components/ui/button"
import { Slider } from "@/components/ui/slider"
import { Switch } from "@/components/ui/switch"
import {
  useAppearance,
  useThemeColor,
  useZoomLevel,
  useWelcomeQuickActions,
  useChatAnimationsSetting,
  useChatContentWidth,
  useKeepOpenedConversations,
} from "@/hooks/use-appearance"
import {
  CHAT_CONTENT_DEFAULT,
  CHAT_CONTENT_MIN,
  chatContentWidthCeiling,
} from "@/lib/chat-content-width"
import {
  offeredTerminalThemes,
  offeredThemes,
  setTerminalColorsChoice,
  shownExtensionTheme as findShownExtensionTheme,
  useTerminalColorsChoice,
  type ExtensionThemeChoice,
} from "@/lib/extensions/declarative-contributions"
import { cn } from "@/lib/utils"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  DEFAULT_ZOOM_LEVEL,
  THEME_COLOR_PREVIEW,
  THEME_COLORS,
  ZOOM_LEVELS,
  type ThemeColor,
  type ZoomLevel,
} from "@/lib/theme-presets"
import { PetManagerSection } from "./pet-manager-section"
import { FontSettingsSection } from "./font-settings-section"
import { WorkspaceBackgroundSection } from "./workspace-background-section"
import { CustomStyleSection } from "./custom-style-section"
import { ChatHtmlSettingsSection } from "./chat-html-settings"

/**
 * 屏幕可用宽度（CSS px），用作聊天宽度滑块上限的依据——主窗口铺满屏幕时聊天列
 * 能达到的最宽值。不用 window.innerWidth：桌面端设置页是独立窗口，量到的是它自己
 * 的宽度。实际显示宽度另由 CSS 按所在列的宽度再封顶（见 chat-content-w）。
 */
function readScreenWidth(): number {
  return typeof window === "undefined" ? 0 : (window.screen?.availWidth ?? 0)
}

type ThemeMode = "system" | "light" | "dark"

/** The interface themes extensions offer now (plan deltas D48); none while
 *  the extensions switch is off. */
function useOfferedExtensionThemes(): ExtensionThemeChoice[] {
  const locale = useLocale()
  const enabled = useExtensionsStore((s) => s.enabled)
  const extensions = useExtensionsStore((s) => s.extensions)
  return useMemo(
    () => offeredThemes({ enabled, extensions }, locale),
    [enabled, extensions, locale]
  )
}

/**
 * The "from extensions" group next to the built-in theme presets. An
 * extension theme overrides the preset's tokens (the user's own custom
 * tokens still go on top); picking a built-in preset clears it.
 */
export function ExtensionThemeOptions({
  choices,
}: {
  choices: ExtensionThemeChoice[]
}) {
  const t = useTranslations("extensions.U6")
  const { extensionTheme, setExtensionTheme, isDarkMode } = useAppearance()
  const { setTheme } = useTheme()
  if (choices.length === 0) return null
  // A theme may style one mode only: in the other, Codeg's own colors stay.
  // Said on the theme, and once more when it is the one chosen and the
  // interface is in the mode it leaves alone.
  const onlyOf = (choice: ExtensionThemeChoice) =>
    choice.styles.dark && !choice.styles.light
      ? "dark"
      : choice.styles.light && !choice.styles.dark
        ? "light"
        : null
  const active = choices.find((choice) => choice.key === extensionTheme)
  const activeOnly = active ? onlyOf(active) : null
  const unstyled = activeOnly !== null && (activeOnly === "dark") !== isDarkMode
  return (
    <div className="space-y-2">
      <p className="text-xs font-medium text-muted-foreground">
        {t("themeGroupTitle")}
      </p>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 md:grid-cols-4">
        {choices.map((choice) => {
          const isActive = extensionTheme === choice.key
          // A checked literal (`offeredThemes`), safe as an inline color.
          const swatch = isDarkMode
            ? (choice.swatch.dark ?? choice.swatch.light)
            : (choice.swatch.light ?? choice.swatch.dark)
          return (
            <button
              key={choice.key}
              type="button"
              onClick={() => setExtensionTheme(choice.key)}
              aria-pressed={isActive}
              title={choice.extensionTitle}
              className={cn(
                "flex items-center gap-2 rounded-md border px-3 py-2 text-xs transition-colors",
                "hover:bg-accent hover:text-accent-foreground",
                isActive && "border-primary ring-2 ring-primary/30"
              )}
            >
              <span
                className={cn(
                  "size-4 shrink-0 rounded-full border",
                  !swatch && "bg-muted"
                )}
                style={swatch ? { backgroundColor: swatch } : undefined}
                aria-hidden
              />
              <span className="min-w-0 truncate">{choice.title}</span>
              <span className="ms-auto shrink-0 text-2xs text-muted-foreground">
                {onlyOf(choice) === "dark"
                  ? t("darkOnly")
                  : onlyOf(choice) === "light"
                    ? t("lightOnly")
                    : t("fromExtension")}
              </span>
            </button>
          )
        })}
      </div>
      {active && unstyled && (
        <div
          role="status"
          className="flex min-w-0 flex-wrap items-center gap-2 rounded-md bg-muted/60 px-3 py-2 text-xs text-muted-foreground"
        >
          <span className="min-w-0 flex-1">
            {activeOnly === "dark"
              ? t("darkOnlyHint", { title: active.title })
              : t("lightOnlyHint", { title: active.title })}
          </span>
          <Button
            type="button"
            variant="outline"
            size="xs"
            onClick={() => setTheme(activeOnly === "dark" ? "dark" : "light")}
          >
            {activeOnly === "dark" ? t("switchToDark") : t("switchToLight")}
          </Button>
        </div>
      )}
    </div>
  )
}

/** The Select value of "follow the interface theme" (scheme keys all start
 *  with `ext:`). */
const TERMINAL_COLORS_FOLLOW = "follow"

/**
 * Terminal colors (plan deltas D48): the default follows the interface
 * theme (today's colors); extensions add schemes. Shown only while some
 * extension offers one, so with the switch off the page is as before. A
 * chosen scheme that is away shows (and acts) as the default; the choice
 * is kept for when it is back.
 */
export function TerminalColorsSection() {
  const t = useTranslations("extensions.U6")
  const locale = useLocale()
  const enabled = useExtensionsStore((s) => s.enabled)
  const extensions = useExtensionsStore((s) => s.extensions)
  const choice = useTerminalColorsChoice()
  const schemes = useMemo(
    () => offeredTerminalThemes({ enabled, extensions }, locale),
    [enabled, extensions, locale]
  )
  if (schemes.length === 0) return null
  const value =
    choice !== null && schemes.some((scheme) => scheme.key === choice)
      ? choice
      : TERMINAL_COLORS_FOLLOW
  return (
    <section className="rounded-xl border bg-card p-4 space-y-4">
      <div className="flex items-center gap-2">
        <SquareTerminal className="h-4 w-4 text-muted-foreground" />
        <h2 className="text-sm font-semibold">
          {t("terminalColors.sectionTitle")}
        </h2>
      </div>

      <p className="text-xs text-muted-foreground leading-5">
        {t("terminalColors.sectionDescription")}
      </p>

      <Select
        value={value}
        onValueChange={(next) =>
          setTerminalColorsChoice(next === TERMINAL_COLORS_FOLLOW ? null : next)
        }
      >
        <SelectTrigger className="w-56" aria-label={t("terminalColors.label")}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent align="start">
          <SelectItem value={TERMINAL_COLORS_FOLLOW}>
            {t("terminalColors.follow")}
          </SelectItem>
          {schemes.map((scheme) => (
            <SelectItem key={scheme.key} value={scheme.key}>
              <span className="inline-flex items-center gap-2">
                {scheme.title}
                <span className="text-2xs text-muted-foreground">
                  {t("fromExtension")}
                </span>
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </section>
  )
}

export function AppearanceSettings() {
  const t = useTranslations("AppearanceSettings")
  const { theme, resolvedTheme, setTheme } = useTheme()
  const { themeColor, setThemeColor } = useThemeColor()
  const { extensionTheme, setExtensionTheme } = useAppearance()
  const extensionThemes = useOfferedExtensionThemes()
  // An extension theme is shown in place of the preset highlight only while
  // its extension is here; away, the preset is what applies.
  const shownExtensionTheme = findShownExtensionTheme(
    extensionThemes,
    extensionTheme
  )
  const extensionThemeShown = shownExtensionTheme !== null
  const { zoomLevel, setZoomLevel } = useZoomLevel()
  const { showWelcomeQuickActions, setShowWelcomeQuickActions } =
    useWelcomeQuickActions()
  const { chatAnimations, setChatAnimations } = useChatAnimationsSetting()
  const { chatContentWidth, setChatContentWidth } = useChatContentWidth()
  const [screenWidth] = useState(readScreenWidth)
  // 宽度以 100% 缩放下的 px 计（随缩放一起放大），所以同一块屏幕在高缩放下能放下
  // 的宽度更小。
  const chatWidthMax = chatContentWidthCeiling(screenWidth, zoomLevel / 100)
  const { keepOpenedConversations, setKeepOpenedConversations } =
    useKeepOpenedConversations()

  const resolvedThemeLabel =
    resolvedTheme === "dark"
      ? t("resolvedTheme.dark")
      : resolvedTheme === "light"
        ? t("resolvedTheme.light")
        : t("resolvedTheme.unknown")

  return (
    <ScrollArea className="h-full">
      <div className="w-full space-y-4 p-3 md:p-4">
        {/* ===== Theme Mode ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <Sun className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">{t("sectionTitle")}</h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("sectionDescription")}
          </p>

          <div className="space-y-2">
            <label className="text-xs font-medium text-muted-foreground">
              {t("themeMode")}
            </label>
            <Select
              value={theme ?? "system"}
              onValueChange={(value) => {
                setTheme(value as ThemeMode)
                if (
                  typeof window !== "undefined" &&
                  "__TAURI_INTERNALS__" in window
                ) {
                  import("@/lib/tauri").then((t) =>
                    t.updateAppearanceMode(value).catch(() => {})
                  )
                }
              }}
            >
              <SelectTrigger className="w-56">
                <SelectValue placeholder={t("placeholder")} />
              </SelectTrigger>
              <SelectContent align="start">
                <SelectItem value="system">
                  <span className="inline-flex items-center gap-2">
                    <Monitor className="h-3.5 w-3.5" />
                    {t("system")}
                  </span>
                </SelectItem>
                <SelectItem value="light">
                  <span className="inline-flex items-center gap-2">
                    <Sun className="h-3.5 w-3.5" />
                    {t("light")}
                  </span>
                </SelectItem>
                <SelectItem value="dark">
                  <span className="inline-flex items-center gap-2">
                    <Moon className="h-3.5 w-3.5" />
                    {t("dark")}
                  </span>
                </SelectItem>
              </SelectContent>
            </Select>
            <p
              className="text-2xs text-muted-foreground"
              suppressHydrationWarning
            >
              {t("currentTheme", { theme: resolvedThemeLabel })}
            </p>
          </div>
        </section>

        {/* ===== Theme Color ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <span
              className="size-4 rounded-full border"
              style={{ backgroundColor: THEME_COLOR_PREVIEW[themeColor] }}
              aria-hidden
            />
            <h2 className="text-sm font-semibold">
              {t("themeColor.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("themeColor.sectionDescription")}
          </p>

          <div className="grid grid-cols-3 gap-2 sm:grid-cols-4 md:grid-cols-6">
            {THEME_COLORS.map((color) => {
              const isActive = themeColor === color && !extensionThemeShown
              return (
                <button
                  key={color}
                  type="button"
                  onClick={() => {
                    setThemeColor(color as ThemeColor)
                    // A built-in preset replaces an extension theme.
                    if (extensionTheme !== null) setExtensionTheme(null)
                  }}
                  aria-pressed={isActive}
                  className={cn(
                    "flex items-center gap-2 rounded-md border px-3 py-2 text-xs transition-colors",
                    "hover:bg-accent hover:text-accent-foreground",
                    isActive && "border-primary ring-2 ring-primary/30"
                  )}
                >
                  <span
                    className="size-4 shrink-0 rounded-full border"
                    style={{ backgroundColor: THEME_COLOR_PREVIEW[color] }}
                    aria-hidden
                  />
                  <span className="truncate">
                    {t(`themeColor.options.${color}`)}
                  </span>
                </button>
              )
            })}
          </div>

          <ExtensionThemeOptions choices={extensionThemes} />

          <p className="text-2xs text-muted-foreground">
            {t("themeColor.current", {
              // The extension theme in place of the preset names itself.
              color:
                shownExtensionTheme !== null
                  ? shownExtensionTheme.title
                  : t(`themeColor.options.${themeColor}`),
            })}
          </p>
        </section>

        {/* ===== Custom style (token overrides + free-form CSS) ===== */}
        <CustomStyleSection />

        {/* ===== Zoom Level ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <Type className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">
              {t("zoomLevel.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("zoomLevel.sectionDescription")}
          </p>

          <div className="space-y-2">
            <Select
              value={String(zoomLevel)}
              onValueChange={(value) =>
                setZoomLevel(parseInt(value, 10) as ZoomLevel)
              }
            >
              <SelectTrigger className="w-56">
                <SelectValue placeholder={t("zoomLevel.placeholder")} />
              </SelectTrigger>
              <SelectContent align="start">
                {ZOOM_LEVELS.map((z) => (
                  <SelectItem key={z} value={String(z)}>
                    {z}%
                    {z === DEFAULT_ZOOM_LEVEL
                      ? ` (${t("zoomLevel.default")})`
                      : ""}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-2xs text-muted-foreground">
              {t("zoomLevel.current", { zoom: zoomLevel })}
            </p>
          </div>
        </section>

        {/* ===== Fonts ===== */}
        <FontSettingsSection />

        {/* ===== Terminal colors (extensions only) ===== */}
        <TerminalColorsSection />

        {/* ===== Workspace background ===== */}
        <WorkspaceBackgroundSection />

        {/* ===== Conversation tabs ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <PanelsTopLeft className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">
              {t("conversationTabs.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("conversationTabs.sectionDescription")}
          </p>

          <label className="flex items-center gap-2">
            <Switch
              checked={keepOpenedConversations}
              onCheckedChange={setKeepOpenedConversations}
            />
            <span className="text-xs text-muted-foreground">
              {t("conversationTabs.keepOpened")}
            </span>
          </label>
        </section>

        {/* ===== New conversation — mode selection area ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <LayoutGrid className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">
              {t("welcomePanel.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("welcomePanel.sectionDescription")}
          </p>

          <label className="flex items-center gap-2">
            <Switch
              checked={showWelcomeQuickActions}
              onCheckedChange={setShowWelcomeQuickActions}
            />
            <span className="text-xs text-muted-foreground">
              {t("welcomePanel.showQuickActions")}
            </span>
          </label>
        </section>

        {/* ===== Chat animations ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <Sparkles className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">
              {t("chatAnimations.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("chatAnimations.sectionDescription")}
          </p>

          <label className="flex items-center gap-2">
            <Switch
              checked={chatAnimations}
              onCheckedChange={setChatAnimations}
            />
            <span className="text-xs text-muted-foreground">
              {t("chatAnimations.enable")}
            </span>
          </label>
        </section>

        <ChatHtmlSettingsSection />

        {/* ===== Chat content width ===== */}
        <section className="rounded-xl border bg-card p-4 space-y-4">
          <div className="flex items-center gap-2">
            <MoveHorizontal className="h-4 w-4 text-muted-foreground" />
            <h2 className="text-sm font-semibold">
              {t("chatWidth.sectionTitle")}
            </h2>
          </div>

          <p className="text-xs text-muted-foreground leading-5">
            {t("chatWidth.sectionDescription")}
          </p>

          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs text-muted-foreground">
                {t("chatWidth.label")}
              </span>
              <span className="text-xs tabular-nums text-muted-foreground">
                {chatContentWidth === null
                  ? t("chatWidth.default", { width: CHAT_CONTENT_DEFAULT })
                  : `${chatContentWidth}px`}
              </span>
            </div>
            <Slider
              value={[
                Math.min(
                  chatContentWidth ?? CHAT_CONTENT_DEFAULT,
                  chatWidthMax
                ),
              ]}
              min={CHAT_CONTENT_MIN}
              max={chatWidthMax}
              step={8}
              onValueChange={([v]) => setChatContentWidth(v)}
              aria-label={t("chatWidth.label")}
            />
            <div className="flex items-center justify-between gap-2">
              <p className="text-2xs text-muted-foreground leading-4">
                {t("chatWidth.hint")}
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={chatContentWidth === null}
                onClick={() => setChatContentWidth(null)}
              >
                {t("chatWidth.reset")}
              </Button>
            </div>
          </div>
        </section>

        {/* ===== Desktop Pet ===== */}
        <PetManagerSection />
      </div>
    </ScrollArea>
  )
}
